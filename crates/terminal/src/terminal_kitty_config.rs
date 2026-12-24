//! Reads the colours of a `kitty.conf`. Following its includes is left to the
//! caller, who reads the files.

use settings::TerminalColorScheme;

use crate::terminal_color_scheme_import::{ansi_slots, normalized_color};

#[derive(Debug, PartialEq, Eq)]
pub enum KittyLine {
    Include(String),
    Setting { key: String, value: String },
}

/// The lines of a config that say something, in order.
pub fn kitty_lines(text: &str) -> Vec<KittyLine> {
    // A line that begins with a backslash goes on from the one before it.
    let mut joined: Vec<String> = Vec::new();
    for line in text.lines() {
        match (line.trim_start().strip_prefix('\\'), joined.last_mut()) {
            (Some(rest), Some(previous)) => previous.push_str(rest),
            _ => joined.push(line.to_string()),
        }
    }
    joined
        .iter()
        .filter_map(|line| {
            let line = line.trim();
            if line.starts_with('#') {
                return None;
            }
            let (key, value) = line.split_once(char::is_whitespace)?;
            let value = value.trim_start().to_string();
            Some(if key == "include" {
                KittyLine::Include(value)
            } else {
                KittyLine::Setting {
                    key: key.to_string(),
                    value,
                }
            })
        })
        .collect()
}

/// Sets the colour `key` names. Every other key is ignored.
pub fn set_kitty_color(colors: &mut TerminalColorScheme, key: &str, value: &str) {
    let slot = match key {
        "foreground" => &mut colors.foreground,
        "background" => &mut colors.background,
        "cursor" => &mut colors.cursor,
        "selection_foreground" => &mut colors.selection_foreground,
        "selection_background" => &mut colors.selection_background,
        _ => {
            let index = key
                .strip_prefix("color")
                .and_then(|index| index.parse::<usize>().ok());
            let Some(slot) = index.and_then(|index| ansi_slots(colors).into_iter().nth(index))
            else {
                return;
            };
            slot
        }
    };
    // `none` takes an earlier colour back, and a comment may follow one.
    match value.split_whitespace().next() {
        Some("none") => *slot = None,
        Some(value) => {
            if let Some(color) = normalized_color(value) {
                *slot = Some(color);
            }
        }
        None => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn colors(text: &str) -> TerminalColorScheme {
        let mut colors = TerminalColorScheme::default();
        for line in kitty_lines(text) {
            if let KittyLine::Setting { key, value } = line {
                set_kitty_color(&mut colors, &key, &value);
            }
        }
        colors
    }

    fn some(color: &str) -> Option<String> {
        Some(color.to_string())
    }

    #[test]
    fn kitty_colours_are_read() {
        let mut text = concat!(
            "# a comment\n",
            "\n",
            "background #1A1B26\n",
            "foreground\t#c0c0f5\r\n",
            "  cursor   #f00  \n",
            "selection_background #283457 # blue\n",
            "selection_foreground #ffffff\n",
            "font_family Iosevka\n",
        )
        .to_string();
        for index in 0..16 {
            text.push_str(&format!("color{index} #0000{index:02x}\n"));
        }
        let colors = colors(&text);
        assert_eq!(colors.background, some("#1a1b26"));
        assert_eq!(colors.foreground, some("#c0c0f5"));
        assert_eq!(colors.cursor, some("#ff0000"));
        assert_eq!(colors.selection_background, some("#283457"));
        assert_eq!(colors.selection_foreground, some("#ffffff"));
        assert_eq!(colors.black, some("#000000"));
        assert_eq!(colors.red, some("#000001"));
        assert_eq!(colors.white, some("#000007"));
        assert_eq!(colors.bright_black, some("#000008"));
        assert_eq!(colors.bright_white, some("#00000f"));
    }

    #[test]
    fn later_lines_win_a_line_may_go_on_and_none_resets() {
        let colors = colors(concat!(
            "background #111111\n",
            "background\n",
            "  \\ #222222\n",
            "cursor #333333\n",
            "cursor none\n",
        ));
        assert_eq!(colors.background, some("#222222"));
        assert_eq!(colors.cursor, None);
    }

    #[test]
    fn what_is_not_a_colour_is_left_alone() {
        let colors = colors(concat!(
            "background red\n",
            "foreground #12345\n",
            "color16 #ffffff\n",
            "color256 #ffffff\n",
            "colorful #ffffff\n",
            "#background #ffffff\n",
            "background\n",
            "\\ \n",
            "\u{0}\u{1}\u{fffd} = é\n",
        ));
        assert_eq!(colors, TerminalColorScheme::default());
    }

    #[test]
    fn includes_are_named_in_their_place_and_nothing_that_runs_is() {
        let lines = kitty_lines(concat!(
            "color1 #ff0000\n",
            "include  themes/night.conf \n",
            "geninclude gen.py\n",
            "envinclude KITTY_CONF_*\n",
            "color2 #00ff00\n",
        ));
        let include: Vec<&KittyLine> = lines
            .iter()
            .filter(|line| matches!(line, KittyLine::Include(_)))
            .collect();
        assert_eq!(
            include,
            [&KittyLine::Include("themes/night.conf".to_string())]
        );
        assert_eq!(
            lines.get(1),
            Some(&KittyLine::Include("themes/night.conf".to_string()))
        );
    }
}
