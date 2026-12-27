//! Keys as the kitty keyboard protocol encodes them, for a program that asked.
//! <https://sw.kovidgoyal.net/kitty/keyboard-protocol/>

use alacritty_terminal::term::TermMode;
use gpui::Keystroke;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyEventKind {
    Press,
    Repeat,
    Release,
}

/// Whether the program asked for any key to be sent another way.
pub fn is_requested(mode: &TermMode) -> bool {
    mode.intersects(
        TermMode::DISAMBIGUATE_ESC_CODES
            | TermMode::REPORT_EVENT_TYPES
            | TermMode::REPORT_ALL_KEYS_AS_ESC,
    )
}

/// The first of the codes the protocol gives F13 and the keys after it.
const F13: u32 = 57376;

#[derive(Clone, Copy)]
enum Code {
    /// A key that types a character, by the one it types without Shift.
    Text(char),
    /// `CSI number u`.
    Number(u32),
    /// `CSI 1;modifiers letter`, or `CSI letter` with nothing else to say.
    Letter(char),
    /// `CSI number;modifiers ~`.
    Tilde(u32),
}

fn code(name: &str) -> Option<Code> {
    Some(match name {
        "escape" => Code::Number(27),
        "enter" => Code::Number(13),
        "tab" => Code::Number(9),
        "backspace" | "back" => Code::Number(127),
        "space" => Code::Text(' '),
        "up" => Code::Letter('A'),
        "down" => Code::Letter('B'),
        "right" => Code::Letter('C'),
        "left" => Code::Letter('D'),
        "home" => Code::Letter('H'),
        "end" => Code::Letter('F'),
        "f1" => Code::Letter('P'),
        "f2" => Code::Letter('Q'),
        "f3" => Code::Tilde(13),
        "f4" => Code::Letter('S'),
        "insert" => Code::Tilde(2),
        "delete" => Code::Tilde(3),
        "pageup" => Code::Tilde(5),
        "pagedown" => Code::Tilde(6),
        "f5" => Code::Tilde(15),
        "f6" => Code::Tilde(17),
        "f7" => Code::Tilde(18),
        "f8" => Code::Tilde(19),
        "f9" => Code::Tilde(20),
        "f10" => Code::Tilde(21),
        "f11" => Code::Tilde(23),
        "f12" => Code::Tilde(24),
        _ => {
            let function_key = name
                .strip_prefix('f')
                .and_then(|number| number.parse::<u32>().ok());
            if let Some(number @ 13..=35) = function_key {
                return Some(Code::Number(F13 + number - 13));
            }
            let mut characters = name.chars();
            let character = characters.next()?;
            if characters.next().is_some() {
                return None;
            }
            Code::Text(character)
        }
    })
}

/// The bytes the protocol sends for a key. `None` leaves a press or a repeat to
/// be sent as it is without the protocol, and says nothing of a release.
pub fn encode(
    keystroke: &Keystroke,
    kind: KeyEventKind,
    mode: &TermMode,
    option_as_meta: bool,
) -> Option<String> {
    // The platform key is for Zode's own shortcuts.
    if !is_requested(mode) || keystroke.modifiers.platform {
        return None;
    }
    let report_events = mode.contains(TermMode::REPORT_EVENT_TYPES);
    let report_all = mode.contains(TermMode::REPORT_ALL_KEYS_AS_ESC);
    if kind == KeyEventKind::Release && !report_events {
        return None;
    }
    let code = code(&keystroke.key)?;
    let shift = keystroke.modifiers.shift;
    let control = keystroke.modifiers.control;
    let mut alt = keystroke.modifiers.alt;
    // A Mac's Option composes characters unless it is set to be Meta.
    if alt && matches!(code, Code::Text(_)) && cfg!(target_os = "macos") && !option_as_meta {
        if !control {
            return None;
        }
        alt = false;
    }

    // Enter, Tab and Backspace stay as a shell reads them, so that one can
    // still be used after a program that did not take its request back.
    let shell_key = matches!(code, Code::Number(9 | 13 | 127));
    if kind == KeyEventKind::Release && shell_key && !report_all {
        return None;
    }
    let scrolls = shift
        && !control
        && !alt
        && matches!(
            keystroke.key.as_str(),
            "pageup" | "pagedown" | "home" | "end"
        )
        && !mode.contains(TermMode::ALT_SCREEN);
    if scrolls && !report_all {
        return None;
    }

    let functional = match code {
        Code::Letter(_) | Code::Tilde(_) => true,
        Code::Number(number) => number >= F13,
        Code::Text(_) => false,
    };
    let ambiguous = keystroke.key == "escape"
        || control
        || alt
        || (shift && shell_key)
        // These have other codes here than without the protocol.
        || matches!(keystroke.key.as_str(), "f1" | "f2" | "f3" | "f4");
    let repeated = kind == KeyEventKind::Repeat && report_events;
    let as_sequence = report_all
        || kind == KeyEventKind::Release
        || (functional && (shift || control || alt || repeated))
        || matches!(code, Code::Number(F13..))
        || (mode.contains(TermMode::DISAMBIGUATE_ESC_CODES) && ambiguous);
    if !as_sequence {
        return None;
    }

    let modifiers = 1 + u32::from(shift) + 2 * u32::from(alt) + 4 * u32::from(control);
    let event = match kind {
        KeyEventKind::Release => ":3",
        _ if repeated => ":2",
        _ => "",
    };
    let text = match code {
        Code::Text(_)
            if report_all
                && mode.contains(TermMode::REPORT_ASSOCIATED_TEXT)
                && kind != KeyEventKind::Release
                && !control =>
        {
            associated_text(keystroke)
        }
        _ => String::new(),
    };
    let parameters = if modifiers > 1 || !event.is_empty() || !text.is_empty() {
        format!(";{modifiers}{event}")
    } else {
        String::new()
    };

    Some(match code {
        Code::Letter(letter) if parameters.is_empty() => format!("\x1b[{letter}"),
        Code::Letter(letter) => format!("\x1b[1{parameters}{letter}"),
        Code::Tilde(number) => format!("\x1b[{number}{parameters}~"),
        Code::Number(number) => format!("\x1b[{number}{parameters}u"),
        Code::Text(character) => {
            let unshifted = character.to_lowercase().next().unwrap_or(character);
            let shifted = (shift && mode.contains(TermMode::REPORT_ALTERNATE_KEYS))
                .then(|| shifted_character(keystroke, unshifted))
                .filter(|shifted| *shifted != unshifted)
                .map(|shifted| format!(":{}", u32::from(shifted)))
                .unwrap_or_default();
            format!("\x1b[{}{shifted}{parameters}{text}u", u32::from(unshifted))
        }
    })
}

fn shifted_character(keystroke: &Keystroke, unshifted: char) -> char {
    let typed = keystroke.key_char.as_deref().and_then(|typed| {
        let mut characters = typed.chars();
        let first = characters.next()?;
        characters.next().is_none().then_some(first)
    });
    typed.unwrap_or_else(|| unshifted.to_uppercase().next().unwrap_or(unshifted))
}

/// `;` and the code points of what the key types, or nothing.
fn associated_text(keystroke: &Keystroke) -> String {
    let Some(typed) = keystroke.key_char.as_deref() else {
        return String::new();
    };
    if typed.is_empty() || typed.chars().any(char::is_control) {
        return String::new();
    }
    let code_points: Vec<String> = typed
        .chars()
        .map(|character| u32::from(character).to_string())
        .collect();
    format!(";{}", code_points.join(":"))
}

#[cfg(test)]
mod tests {
    use super::{KeyEventKind::*, *};

    const DISAMBIGUATE: TermMode = TermMode::DISAMBIGUATE_ESC_CODES;

    fn events() -> TermMode {
        DISAMBIGUATE | TermMode::REPORT_EVENT_TYPES
    }

    fn all() -> TermMode {
        DISAMBIGUATE | TermMode::REPORT_ALL_KEYS_AS_ESC
    }

    fn keystroke(keys: &str, key_char: Option<&str>) -> Keystroke {
        let mut keystroke = Keystroke::parse(keys).unwrap();
        keystroke.key_char = key_char.map(str::to_string);
        keystroke
    }

    fn check(mode: TermMode, table: &[(&str, KeyEventKind, Option<&str>)]) {
        for (keys, kind, expected) in table {
            assert_eq!(
                encode(&keystroke(keys, None), *kind, &mode, true).as_deref(),
                *expected,
                "{keys} {kind:?} in {mode:?}"
            );
        }
    }

    #[test]
    fn nothing_is_encoded_for_a_program_that_did_not_ask() {
        let modifiers = [
            "",
            "shift-",
            "alt-",
            "ctrl-",
            "cmd-",
            "ctrl-shift-",
            "alt-shift-",
            "ctrl-alt-",
        ];
        let keys = [
            "a",
            "1",
            "space",
            "enter",
            "tab",
            "escape",
            "backspace",
            "up",
            "home",
            "pageup",
            "delete",
            "insert",
            "f1",
            "f5",
            "f13",
        ];
        let modes = [
            TermMode::NONE,
            TermMode::APP_CURSOR | TermMode::ALT_SCREEN,
            TermMode::APP_KEYPAD | TermMode::BRACKETED_PASTE,
            // Neither says how a key is to be sent on its own.
            TermMode::REPORT_ALTERNATE_KEYS | TermMode::REPORT_ASSOCIATED_TEXT,
        ];
        for mode in modes {
            assert!(!is_requested(&mode), "{mode:?}");
            for modifier in modifiers {
                for key in keys {
                    let keys = format!("{modifier}{key}");
                    for kind in [Press, Repeat, Release] {
                        let encoded = encode(&keystroke(&keys, Some("a")), kind, &mode, true);
                        assert_eq!(encoded, None, "{keys} {kind:?} in {mode:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn disambiguating_sends_the_keys_that_could_be_mistaken() {
        check(
            DISAMBIGUATE,
            &[
                ("escape", Press, Some("\x1b[27u")),
                ("ctrl-c", Press, Some("\x1b[99;5u")),
                ("ctrl-i", Press, Some("\x1b[105;5u")),
                ("ctrl-[", Press, Some("\x1b[91;5u")),
                ("ctrl-space", Press, Some("\x1b[32;5u")),
                ("alt-x", Press, Some("\x1b[120;3u")),
                ("alt-shift-x", Press, Some("\x1b[120;4u")),
                ("ctrl-shift-x", Press, Some("\x1b[120;6u")),
                ("ctrl-1", Press, Some("\x1b[49;5u")),
                ("shift-enter", Press, Some("\x1b[13;2u")),
                ("ctrl-enter", Press, Some("\x1b[13;5u")),
                ("alt-enter", Press, Some("\x1b[13;3u")),
                ("shift-tab", Press, Some("\x1b[9;2u")),
                ("ctrl-backspace", Press, Some("\x1b[127;5u")),
                ("ctrl-up", Press, Some("\x1b[1;5A")),
                ("shift-delete", Press, Some("\x1b[3;2~")),
                ("f1", Press, Some("\x1b[P")),
                ("f3", Press, Some("\x1b[13~")),
                ("shift-f5", Press, Some("\x1b[15;2~")),
                ("f13", Press, Some("\x1b[57376u")),
                // As without the protocol: what types text, and the three keys
                // a shell still needs after a program that did not clean up.
                ("a", Press, None),
                ("shift-a", Press, None),
                ("space", Press, None),
                ("shift-space", Press, None),
                ("enter", Press, None),
                ("tab", Press, None),
                ("backspace", Press, None),
                ("up", Press, None),
                ("pageup", Press, None),
                // Zode's own shortcuts.
                ("cmd-up", Press, None),
                // Releases and repeats were not asked for.
                ("ctrl-c", Release, None),
                ("ctrl-c", Repeat, Some("\x1b[99;5u")),
                ("up", Repeat, None),
            ],
        );
    }

    #[test]
    fn repeats_and_releases_are_told_when_asked_for() {
        check(
            events(),
            &[
                ("a", Press, None),
                ("a", Repeat, None),
                ("a", Release, Some("\x1b[97;1:3u")),
                ("shift-a", Release, Some("\x1b[97;2:3u")),
                ("ctrl-c", Repeat, Some("\x1b[99;5:2u")),
                ("ctrl-c", Release, Some("\x1b[99;5:3u")),
                ("escape", Release, Some("\x1b[27;1:3u")),
                ("up", Repeat, Some("\x1b[1;1:2A")),
                ("up", Release, Some("\x1b[1;1:3A")),
                ("delete", Release, Some("\x1b[3;1:3~")),
                ("enter", Release, None),
                ("tab", Release, None),
                ("backspace", Release, None),
                ("enter", Repeat, None),
            ],
        );
    }

    #[test]
    fn every_key_is_a_sequence_when_all_are_asked_for() {
        check(
            all(),
            &[
                ("a", Press, Some("\x1b[97u")),
                ("shift-a", Press, Some("\x1b[97;2u")),
                ("space", Press, Some("\x1b[32u")),
                ("enter", Press, Some("\x1b[13u")),
                ("tab", Press, Some("\x1b[9u")),
                ("backspace", Press, Some("\x1b[127u")),
                ("up", Press, Some("\x1b[A")),
                ("home", Press, Some("\x1b[H")),
                ("insert", Press, Some("\x1b[2~")),
                ("shift-pageup", Press, Some("\x1b[5;2~")),
            ],
        );
        check(
            all() | TermMode::REPORT_EVENT_TYPES,
            &[("enter", Release, Some("\x1b[13;1:3u"))],
        );
    }

    #[test]
    fn the_shifted_character_and_the_text_are_added_when_asked_for() {
        let mode = all() | TermMode::REPORT_ALTERNATE_KEYS;
        let shifted = keystroke("shift-a", Some("A"));
        assert_eq!(
            encode(&shifted, Press, &mode, true).as_deref(),
            Some("\x1b[97:65;2u")
        );
        assert_eq!(
            encode(
                &shifted,
                Press,
                &(mode | TermMode::REPORT_ASSOCIATED_TEXT),
                true
            )
            .as_deref(),
            Some("\x1b[97:65;2;65u")
        );
        assert_eq!(
            encode(
                &keystroke("a", Some("a")),
                Press,
                &(all() | TermMode::REPORT_ASSOCIATED_TEXT),
                true
            )
            .as_deref(),
            Some("\x1b[97;1;97u")
        );
    }

    /// Without Option as Meta, a Mac's Option composes characters, which the
    /// input method then types.
    #[test]
    fn option_composes_on_a_mac_unless_it_is_meta() {
        let composed = keystroke("alt-e", Some("´"));
        let expected = (!cfg!(target_os = "macos")).then_some("\x1b[101;3u");
        for mode in [DISAMBIGUATE, all()] {
            assert_eq!(encode(&composed, Press, &mode, false).as_deref(), expected);
        }
        // Keys that type nothing keep their Alt.
        assert_eq!(
            encode(&keystroke("alt-left", None), Press, &DISAMBIGUATE, false).as_deref(),
            Some("\x1b[1;3D")
        );
    }

    #[test]
    fn shift_still_scrolls_the_primary_screen() {
        check(
            DISAMBIGUATE,
            &[("shift-pageup", Press, None), ("shift-home", Press, None)],
        );
        check(
            DISAMBIGUATE | TermMode::ALT_SCREEN,
            &[("shift-pageup", Press, Some("\x1b[5;2~"))],
        );
    }

    #[test]
    fn a_key_the_protocol_has_no_code_for_is_left_alone() {
        check(all(), &[("fn", Press, None), ("capslock", Press, None)]);
    }
}
