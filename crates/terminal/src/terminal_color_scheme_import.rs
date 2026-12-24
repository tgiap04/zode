//! Reads terminal colour schemes written for Ghostty and Warp. Only colours and
//! names are kept; everything else in those files is ignored.

use anyhow::{Context as _, Result};
use collections::HashMap;
use settings::TerminalColorScheme;

use crate::terminal_color_scheme::{ImportedScheme, parse_hex_color};

/// Names become settings keys and picker rows.
const MAX_NAME_CHARS: usize = 80;

/// A downloaded config can hold thousands of values that are not read, so only
/// the first few are logged, and only their beginning.
const MAX_LOGGED_VALUES: usize = 10;
const MAX_LOGGED_VALUE_CHARS: usize = 64;

/// Every entry of a Warp theme carries its parents' keys, so their length and
/// number are bounded or one long key would be copied for every line under it.
/// No colour is nearly this long or this deep.
const MAX_WARP_KEY_BYTES: usize = 64;
const MAX_WARP_PARENTS: usize = 2;

/// What a Ghostty config or theme file says about colours.
#[derive(Debug, Default, PartialEq)]
pub struct GhosttyConfig {
    pub colors: TerminalColorScheme,
    pub theme: Option<GhosttyTheme>,
}

/// The `theme` key of a Ghostty config.
#[derive(Debug, PartialEq, Eq)]
pub enum GhosttyTheme {
    Single(String),
    LightDark { light: String, dark: String },
}

pub fn parse_ghostty(text: &str) -> GhosttyConfig {
    read_ghostty(text, &mut |key, value| {
        log::warn!("Ghostty `{key}`: cannot read the colour `{value}`, ignoring it");
    })
}

fn read_ghostty(text: &str, report_unread: &mut dyn FnMut(&str, &str)) -> GhosttyConfig {
    let mut reports_left = MAX_LOGGED_VALUES;
    let mut unread = |key: &str, value: &str| {
        if reports_left > 0 {
            reports_left -= 1;
            let value: String = value.chars().take(MAX_LOGGED_VALUE_CHARS).collect();
            report_unread(key, &value);
        }
    };
    let mut config = GhosttyConfig::default();
    for line in text.lines() {
        let line = line.trim();
        // Only a whole line is a comment: a `#` inside a value is a colour.
        if line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let value = unquote(value.trim());
        let colors = &mut config.colors;
        let slot = match key {
            "background" => &mut colors.background,
            "foreground" => &mut colors.foreground,
            "cursor-color" => &mut colors.cursor,
            "selection-background" => &mut colors.selection_background,
            "selection-foreground" => &mut colors.selection_foreground,
            "palette" => {
                if !value.is_empty() && !read_palette_entry(value, colors) {
                    unread(key, value);
                }
                continue;
            }
            "theme" => {
                config.theme = read_theme(value);
                continue;
            }
            _ => continue,
        };
        // An empty value puts the key back to its default.
        if value.is_empty() {
            *slot = None;
        } else if let Some(color) = normalized_color(value) {
            *slot = Some(color);
        } else {
            unread(key, value);
        }
    }
    config
}

/// `N=#rrggbb`, where N picks a palette colour, of which the sixteen ANSI ones
/// are kept. `false` when the entry cannot be read.
fn read_palette_entry(entry: &str, colors: &mut TerminalColorScheme) -> bool {
    let Some((index, value)) = entry.split_once('=') else {
        return false;
    };
    let Ok(index) = index.trim().parse::<usize>() else {
        return false;
    };
    let Some(color) = normalized_color(value.trim()) else {
        return false;
    };
    if let Some(slot) = ansi_slots(colors).into_iter().nth(index) {
        *slot = Some(color);
    }
    true
}

/// The ANSI colours in palette order.
pub(crate) fn ansi_slots(colors: &mut TerminalColorScheme) -> [&mut Option<String>; 16] {
    [
        &mut colors.black,
        &mut colors.red,
        &mut colors.green,
        &mut colors.yellow,
        &mut colors.blue,
        &mut colors.magenta,
        &mut colors.cyan,
        &mut colors.white,
        &mut colors.bright_black,
        &mut colors.bright_red,
        &mut colors.bright_green,
        &mut colors.bright_yellow,
        &mut colors.bright_blue,
        &mut colors.bright_magenta,
        &mut colors.bright_cyan,
        &mut colors.bright_white,
    ]
}

/// One name, or `light:A,dark:B`. A colon alone does not make a pair: a
/// Windows path to a theme file has one too.
fn read_theme(value: &str) -> Option<GhosttyTheme> {
    let mut light = None;
    let mut dark = None;
    for part in value.split(',') {
        let part = part.trim();
        let (slot, name) = if let Some(name) = part.strip_prefix("light:") {
            (&mut light, name)
        } else if let Some(name) = part.strip_prefix("dark:") {
            (&mut dark, name)
        } else {
            continue;
        };
        let name = unquote(name.trim());
        if !name.is_empty() {
            *slot = Some(name.to_string());
        }
    }
    match (light, dark) {
        (Some(light), Some(dark)) => Some(GhosttyTheme::LightDark { light, dark }),
        (Some(name), None) | (None, Some(name)) => Some(GhosttyTheme::Single(name)),
        (None, None) => (!value.is_empty()).then(|| GhosttyTheme::Single(value.to_string())),
    }
}

/// Reads a Warp theme. Only the two-level `key: value` shape those files have
/// is understood, not YAML at large.
pub fn parse_warp(text: &str, file_stem: &str) -> Result<ImportedScheme> {
    let entries = read_nested_entries(text);
    let values: HashMap<&str, &str> = entries
        .iter()
        .map(|(path, value)| (path.as_str(), value.as_str()))
        .collect();
    let color = |path: &str| values.get(path).and_then(|value| normalized_color(value));
    // A gradient is a map in place of the colour; its first colour stands for it.
    let flat_or_gradient = |key: &str| {
        color(key).or_else(|| {
            entries
                .iter()
                .filter(|(path, _)| {
                    path.strip_prefix(key)
                        .is_some_and(|rest| rest.starts_with('.'))
                })
                .find_map(|(_, value)| normalized_color(value))
        })
    };
    let ansi = |group: &str, name: &str| color(&format!("terminal_colors.{group}.{name}"));

    let mut colors = TerminalColorScheme {
        background: Some(flat_or_gradient("background").context("no background colour")?),
        foreground: Some(flat_or_gradient("foreground").context("no foreground colour")?),
        cursor: flat_or_gradient("cursor").or_else(|| flat_or_gradient("accent")),
        selection_background: None,
        selection_foreground: None,
        black: ansi("normal", "black"),
        red: ansi("normal", "red"),
        green: ansi("normal", "green"),
        yellow: ansi("normal", "yellow"),
        blue: ansi("normal", "blue"),
        magenta: ansi("normal", "magenta"),
        cyan: ansi("normal", "cyan"),
        white: ansi("normal", "white"),
        bright_black: ansi("bright", "black"),
        bright_red: ansi("bright", "red"),
        bright_green: ansi("bright", "green"),
        bright_yellow: ansi("bright", "yellow"),
        bright_blue: ansi("bright", "blue"),
        bright_magenta: ansi("bright", "magenta"),
        bright_cyan: ansi("bright", "cyan"),
        bright_white: ansi("bright", "white"),
    };
    anyhow::ensure!(
        ansi_slots(&mut colors).iter().any(|slot| slot.is_some()),
        "no ANSI colour in `terminal_colors`"
    );

    let name = values
        .get("name")
        .and_then(|name| scheme_name(name))
        .or_else(|| scheme_name(file_stem))
        .context("no name")?;
    Ok(ImportedScheme { name, colors })
}

/// Every `key: value` line as its dotted path and value, in file order.
fn read_nested_entries(text: &str) -> Vec<(String, String)> {
    let mut parents: Vec<(usize, &str)> = Vec::new();
    let mut entries = Vec::new();
    for line in text.lines() {
        let content = line.trim_start();
        if content.is_empty() || content.starts_with('#') {
            continue;
        }
        let Some((key, value)) = content.split_once(':') else {
            continue;
        };
        let indent = line.len() - content.len();
        while parents.last().is_some_and(|(parent, _)| *parent >= indent) {
            parents.pop();
        }
        let mut key = unquote(key.trim());
        if key.len() > MAX_WARP_KEY_BYTES {
            key = "?";
        }
        let value = yaml_scalar(value.trim());
        if value.is_empty() {
            parents.push((indent, key));
            continue;
        }
        if parents.len() > MAX_WARP_PARENTS {
            continue;
        }
        let mut path = String::new();
        for (_, parent) in &parents {
            path.push_str(parent);
            path.push('.');
        }
        path.push_str(key);
        entries.push((path, value.to_string()));
    }
    entries
}

fn yaml_scalar(value: &str) -> &str {
    if let Some(quote @ ('"' | '\'')) = value.chars().next() {
        let rest = value.get(1..).unwrap_or_default();
        return rest.split_once(quote).map_or(rest, |(quoted, _)| quoted);
    }
    // YAML reads an unquoted `#rrggbb` as a comment, but theme authors write it.
    if value.starts_with('#') {
        let token = value.split_whitespace().next().unwrap_or_default();
        return if parse_hex_color(token).is_some() {
            token
        } else {
            ""
        };
    }
    value
        .split_once(" #")
        .map_or(value, |(before, _)| before.trim_end())
}

fn unquote(value: &str) -> &str {
    ['"', '\'']
        .into_iter()
        .find_map(|quote| value.strip_prefix(quote)?.strip_suffix(quote))
        .unwrap_or(value)
}

/// The colour as it is kept in settings, `#rrggbb`.
pub(crate) fn normalized_color(value: &str) -> Option<String> {
    let color = parse_hex_color(value)?;
    let byte = |channel: f32| (channel * 255.).round() as u8;
    Some(format!(
        "#{:02x}{:02x}{:02x}",
        byte(color.r),
        byte(color.g),
        byte(color.b)
    ))
}

/// A scheme's name as it is kept in settings, or `None` when nothing is left.
pub fn scheme_name(raw: &str) -> Option<String> {
    let name: String = raw
        .trim()
        .chars()
        .filter(|character| !character.is_control())
        .take(MAX_NAME_CHARS)
        .collect();
    // Settings are written by path, and there `#` and a number names a place
    // in an array: kept, it would replace every saved scheme by one.
    let name = name
        .trim_start_matches(|character: char| character == '#' || character.is_whitespace())
        .trim_end();
    (!name.is_empty()).then(|| name.to_string())
}

/// Whether a scheme with this background belongs to the dark appearance, or
/// `None` when the colour does not parse.
pub fn is_dark(background: &str) -> Option<bool> {
    let color = parse_hex_color(background)?;
    let linear = |channel: f32| {
        if channel <= 0.04045 {
            channel / 12.92
        } else {
            ((channel + 0.055) / 1.055).powf(2.4)
        }
    };
    let luminance = 0.2126 * linear(color.r) + 0.7152 * linear(color.g) + 0.0722 * linear(color.b);
    Some(luminance < 0.5)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn some(color: &str) -> Option<String> {
        Some(color.to_string())
    }

    #[test]
    fn a_scheme_name_never_starts_like_a_place_in_an_array() {
        assert_eq!(scheme_name("#1"), some("1"));
        assert_eq!(scheme_name(" # #\u{7}#0 "), some("0"));
        assert_eq!(scheme_name("C# dark #2"), some("C# dark #2"));
        assert_eq!(scheme_name("#"), None);
        assert_eq!(scheme_name(" # # "), None);
        assert_eq!(scheme_name(""), None);
    }

    #[test]
    fn ghostty_colours_are_read() {
        let config = parse_ghostty(concat!(
            "# a comment\n",
            "\n",
            "background = \"#1A1B26\"\n",
            "foreground=c0c0f5\r\n",
            "  cursor-color = #f00  \n",
            "selection-background = '#283457'\n",
            "selection-foreground = #ffffff\n",
            "palette = 0=#000000\n",
            "palette = 1=#110000\n",
            "palette = 2=#220000\n",
            "palette = 3=#330000\n",
            "palette = 4=#440000\n",
            "palette = 5=#550000\n",
            "palette = 6=#660000\n",
            "palette = 7=#770000\n",
            "palette = 8=#880000\n",
            "palette = 9=#990000\n",
            "palette = 10=aa0000\n",
            "palette = 11 = #bb0000\n",
            "palette = 12=#cc0000\n",
            "palette = 13=#dd0000\n",
            "palette = 14=#ee0000\n",
            "palette = 15=#ff0000\n",
            "font-family = Iosevka\n",
        ));
        assert_eq!(
            config.colors,
            TerminalColorScheme {
                background: some("#1a1b26"),
                foreground: some("#c0c0f5"),
                cursor: some("#ff0000"),
                selection_background: some("#283457"),
                selection_foreground: some("#ffffff"),
                black: some("#000000"),
                red: some("#110000"),
                green: some("#220000"),
                yellow: some("#330000"),
                blue: some("#440000"),
                magenta: some("#550000"),
                cyan: some("#660000"),
                white: some("#770000"),
                bright_black: some("#880000"),
                bright_red: some("#990000"),
                bright_green: some("#aa0000"),
                bright_yellow: some("#bb0000"),
                bright_blue: some("#cc0000"),
                bright_magenta: some("#dd0000"),
                bright_cyan: some("#ee0000"),
                bright_white: some("#ff0000"),
            }
        );
        assert_eq!(config.theme, None);
    }

    #[test]
    fn ghostty_lines_that_say_nothing_usable_are_skipped() {
        let config = parse_ghostty(concat!(
            "palette = 16=#ffffff\n",
            "palette = x=#ffffff\n",
            "palette = #ffffff\n",
            "background = cell-foreground\n",
            "foreground = #12345\n",
            "cursor-color = +1+2+3\n",
            "selection-background = ééé\n",
            "garbage\n",
            "= #ffffff\n",
            "#background = #ffffff\n",
        ));
        assert_eq!(config, GhosttyConfig::default());
    }

    fn unread_values(text: &str) -> Vec<(String, String)> {
        let mut unread = Vec::new();
        read_ghostty(text, &mut |key, value| {
            unread.push((key.to_string(), value.to_string()))
        });
        unread
    }

    #[test]
    fn ghostty_colour_values_that_are_not_read_are_named() {
        let unread = unread_values(concat!(
            "background = black\n",
            "cursor-color = cell-foreground\n",
            "palette = 1=red\n",
            "foreground = #ffffff\n",
            "selection-foreground =\n",
            "font-family = Iosevka\n",
            "palette = 200=#ffffff\n",
        ));
        let expected = [
            ("background", "black"),
            ("cursor-color", "cell-foreground"),
            ("palette", "1=red"),
        ]
        .map(|(key, value)| (key.to_string(), value.to_string()));
        assert_eq!(unread, expected);
    }

    #[test]
    fn a_file_of_unreadable_values_cannot_flood_the_log() {
        let line = format!("background = {}\n", "é".repeat(500));
        let unread = unread_values(&line.repeat(1_000));
        assert_eq!(unread.len(), 10);
        assert!(unread.iter().all(|(_, value)| value.chars().count() == 64));
    }

    #[test]
    fn a_long_or_deeply_nested_warp_key_costs_little() {
        // Every entry repeats its parents' keys, so a long one would be copied
        // once for each line under it.
        let text = format!("{}:\n{}", "k".repeat(10_000), " a: 1\n".repeat(2_000));
        let entries = read_nested_entries(&text);
        assert_eq!(entries.len(), 2_000);
        let longest = entries.iter().map(|(path, _)| path.len()).max();
        assert!(longest <= Some(100), "{longest:?}");
        assert!(parse_warp(&text, "long").is_err());

        let entries = read_nested_entries("a:\n b:\n  c:\n   d: 1\n    e:\n     f: 2\n top: 3\n");
        assert_eq!(entries, [("a.top".to_string(), "3".to_string())]);
    }

    #[test]
    fn ghostty_later_lines_win_and_an_empty_value_resets() {
        let config = parse_ghostty(concat!(
            "background = #111111\n",
            "background = #222222\n",
            "foreground = #333333\n",
            "foreground =\n",
        ));
        assert_eq!(config.colors.background, some("#222222"));
        assert_eq!(config.colors.foreground, None);
    }

    #[test]
    fn ghostty_theme_names_are_read() {
        assert_eq!(
            parse_ghostty("theme = Tokyo Night\n").theme,
            Some(GhosttyTheme::Single("Tokyo Night".to_string()))
        );
        assert_eq!(
            parse_ghostty("theme = light:Rose Pine Dawn, dark:\"Rose Pine\"\n").theme,
            Some(GhosttyTheme::LightDark {
                light: "Rose Pine Dawn".to_string(),
                dark: "Rose Pine".to_string(),
            })
        );
        assert_eq!(
            parse_ghostty("theme = dark:Nord\n").theme,
            Some(GhosttyTheme::Single("Nord".to_string()))
        );
        assert_eq!(
            parse_ghostty("theme = C:\\themes\\Nord\n").theme,
            Some(GhosttyTheme::Single("C:\\themes\\Nord".to_string()))
        );
        assert_eq!(parse_ghostty("theme =\n").theme, None);
    }

    const WARP_THEME: &str = r##"---
name: "Solarized Dark"   # quoted
accent: '#268bd2'
cursor: "#93a1a1"
background: '#002b36'
foreground: #839496
details: darker
terminal_colors:
  bright:
    black: '#002b36'
    red: '#cb4b16'
    green: '#586e75'
    yellow: '#657b83'
    blue: '#839496'
    magenta: '#6c71c4'
    cyan: '#93a1a1'
    white: '#fdf6e3'
  normal:
    black: '#073642'
    red: "#dc322f"
    green: #859900
    yellow: '#b58900'
    blue: '#268bd2'
    magenta: '#d33682'
    cyan: '#2aa198'
    white: '#eee8d5'
"##;

    fn warp(text: &str) -> Result<ImportedScheme> {
        parse_warp(text, "file-stem")
    }

    #[test]
    fn a_warp_theme_is_read() {
        let scheme = warp(WARP_THEME).expect("a complete theme");
        assert_eq!(scheme.name, "Solarized Dark");
        assert_eq!(
            scheme.colors,
            TerminalColorScheme {
                background: some("#002b36"),
                foreground: some("#839496"),
                cursor: some("#93a1a1"),
                selection_background: None,
                selection_foreground: None,
                black: some("#073642"),
                red: some("#dc322f"),
                green: some("#859900"),
                yellow: some("#b58900"),
                blue: some("#268bd2"),
                magenta: some("#d33682"),
                cyan: some("#2aa198"),
                white: some("#eee8d5"),
                bright_black: some("#002b36"),
                bright_red: some("#cb4b16"),
                bright_green: some("#586e75"),
                bright_yellow: some("#657b83"),
                bright_blue: some("#839496"),
                bright_magenta: some("#6c71c4"),
                bright_cyan: some("#93a1a1"),
                bright_white: some("#fdf6e3"),
            }
        );
    }

    #[test]
    fn a_warp_gradient_gives_its_first_colour_and_the_accent_stands_in_for_the_cursor() {
        let scheme = warp(concat!(
            "accent:\r\n",
            "\tleft: '#aa0000'\r\n",
            "\tright: '#bb0000'\r\n",
            "background:\r\n",
            "\ttop: '#101010'\r\n",
            "\tbottom: '#202020'\r\n",
            "foreground: '#eeeeee'\r\n",
            "terminal_colors:\r\n",
            "\tnormal:\r\n",
            "\t\tred: '#ff0000'\r\n",
        ))
        .expect("a theme with a gradient");
        assert_eq!(scheme.name, "file-stem");
        assert_eq!(scheme.colors.background, some("#101010"));
        assert_eq!(scheme.colors.cursor, some("#aa0000"));
        assert_eq!(scheme.colors.red, some("#ff0000"));
        assert_eq!(scheme.colors.bright_red, None);
    }

    #[test]
    fn a_warp_theme_lacking_what_a_terminal_needs_is_refused() {
        let palette = "terminal_colors:\n  normal:\n    red: '#ff0000'\n";
        for (text, reason) in [
            (format!("foreground: '#eeeeee'\n{palette}"), "background"),
            (format!("background: '#000000'\n{palette}"), "foreground"),
            (
                "background: '#000000'\nforeground: '#eeeeee'\n".to_string(),
                "ANSI",
            ),
            ("just some words\n".to_string(), "background"),
        ] {
            let error = warp(&text).expect_err("an incomplete theme");
            assert!(error.to_string().contains(reason), "{error}");
        }
    }

    #[test]
    fn a_name_is_trimmed_and_capped() {
        let body = "background: '#000000'\nforeground: '#ffffff'\nterminal_colors:\n  normal:\n    red: '#ff0000'\n";
        let long = "é".repeat(200);
        let scheme = warp(&format!("name: '  {long}  '\n{body}")).expect("a theme");
        assert_eq!(scheme.name, "é".repeat(80));
        let scheme = warp(&format!("name: '   '\n{body}")).expect("a theme");
        assert_eq!(scheme.name, "file-stem");
    }

    #[test]
    fn darkness_follows_relative_luminance() {
        assert_eq!(is_dark("#000000"), Some(true));
        assert_eq!(is_dark("#ffffff"), Some(false));
        // Mid grey is about 0.22 in linear light, well under half.
        assert_eq!(is_dark("#808080"), Some(true));
        assert_eq!(is_dark("#bbbbbb"), Some(true));
        assert_eq!(is_dark("#bcbcbc"), Some(false));
        assert_eq!(is_dark("black"), None);
    }
}
