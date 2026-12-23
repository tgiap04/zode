//! The tab's mouse and keys as the protocol's input events.

use serde_json::{Value, json};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Modifiers {
    pub alt: bool,
    pub control: bool,
    pub meta: bool,
    pub shift: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseKind {
    Move,
    Down,
    Up,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MouseButton {
    #[default]
    None,
    Left,
    Middle,
    Right,
    Back,
    Forward,
}

#[derive(Clone, Copy, Debug)]
pub struct MouseInput {
    pub kind: MouseKind,
    pub x: f64,
    pub y: f64,
    pub button: MouseButton,
    /// The buttons held, as the DOM's `buttons` bit mask.
    pub buttons: u8,
    pub click_count: u32,
    pub modifiers: Modifiers,
}

#[derive(Clone, Copy, Debug)]
pub struct WheelInput {
    pub x: f64,
    pub y: f64,
    pub delta_x: f64,
    pub delta_y: f64,
    pub modifiers: Modifiers,
}

#[derive(Clone, Debug)]
pub struct KeyInput {
    pub down: bool,
    /// The DOM's `key`: "a", "Enter", "ArrowLeft".
    pub key: String,
    pub text: Option<String>,
    pub repeat: bool,
    pub modifiers: Modifiers,
}

fn modifier_bits(modifiers: Modifiers) -> u8 {
    u8::from(modifiers.alt)
        | u8::from(modifiers.control) << 1
        | u8::from(modifiers.meta) << 2
        | u8::from(modifiers.shift) << 3
}

fn finite(value: f64) -> f64 {
    if value.is_finite() { value } else { 0. }
}

/// `factor` turns a position in the page's CSS pixels into the view's.
pub(crate) fn mouse_event(input: &MouseInput, factor: f64) -> Value {
    let kind = match input.kind {
        MouseKind::Move => "mouseMoved",
        MouseKind::Down => "mousePressed",
        MouseKind::Up => "mouseReleased",
    };
    let button = match input.button {
        MouseButton::None => "none",
        MouseButton::Left => "left",
        MouseButton::Middle => "middle",
        MouseButton::Right => "right",
        MouseButton::Back => "back",
        MouseButton::Forward => "forward",
    };
    json!({
        "type": kind,
        "x": finite(input.x * factor),
        "y": finite(input.y * factor),
        "button": button,
        "buttons": input.buttons,
        "clickCount": input.click_count,
        "modifiers": modifier_bits(input.modifiers),
    })
}

/// The distances scrolled stay in CSS pixels; only the position is the view's.
pub(crate) fn wheel_event(input: &WheelInput, factor: f64) -> Value {
    json!({
        "type": "mouseWheel",
        "x": finite(input.x * factor),
        "y": finite(input.y * factor),
        "deltaX": finite(input.delta_x),
        "deltaY": finite(input.delta_y),
        "modifiers": modifier_bits(input.modifiers),
    })
}

/// The DOM's `code` and the Windows key code of a `key`, as a US layout has
/// them; a character it has not has neither.
fn key_codes(key: &str) -> (String, u32) {
    let mut characters = key.chars();
    let (Some(character), None) = (characters.next(), characters.next()) else {
        let code = match key {
            "Backspace" => 8,
            "Tab" => 9,
            "Enter" => 13,
            "Shift" => return ("ShiftLeft".into(), 16),
            "Control" => return ("ControlLeft".into(), 17),
            "Alt" => return ("AltLeft".into(), 18),
            "Meta" => return ("MetaLeft".into(), 91),
            "CapsLock" => 20,
            "Escape" => 27,
            "PageUp" => 33,
            "PageDown" => 34,
            "End" => 35,
            "Home" => 36,
            "ArrowLeft" => 37,
            "ArrowUp" => 38,
            "ArrowRight" => 39,
            "ArrowDown" => 40,
            "Insert" => 45,
            "Delete" => 46,
            "ContextMenu" => 93,
            function => match function
                .strip_prefix('F')
                .and_then(|n| n.parse::<u32>().ok())
            {
                Some(number @ 1..=24) => 111 + number,
                _ => return (String::new(), 0),
            },
        };
        return (key.to_string(), code);
    };
    if character.is_ascii_alphabetic() {
        let upper = character.to_ascii_uppercase();
        return (format!("Key{upper}"), u32::from(upper));
    }
    let digit = character.to_digit(10).or_else(|| {
        ")!@#$%^&*("
            .find(character)
            .and_then(|at| u32::try_from(at).ok())
    });
    if let Some(digit) = digit {
        return (format!("Digit{digit}"), 48 + digit);
    }
    let (code, number) = match character {
        ' ' => ("Space", 32),
        ';' | ':' => ("Semicolon", 186),
        '=' | '+' => ("Equal", 187),
        ',' | '<' => ("Comma", 188),
        '-' | '_' => ("Minus", 189),
        '.' | '>' => ("Period", 190),
        '/' | '?' => ("Slash", 191),
        '`' | '~' => ("Backquote", 192),
        '[' | '{' => ("BracketLeft", 219),
        '\\' | '|' => ("Backslash", 220),
        ']' | '}' => ("BracketRight", 221),
        '\'' | '"' => ("Quote", 222),
        _ => ("", 0),
    };
    (code.into(), number)
}

/// The editing command a shortcut stands for. A real keyboard gets these from
/// the desktop, which a browser with no window does not ask.
fn editing_command(key: &str, modifiers: Modifiers) -> Option<&'static str> {
    if !(modifiers.control || modifiers.meta) || modifiers.alt {
        return None;
    }
    let moving = |plain, selecting| Some(if modifiers.shift { selecting } else { plain });
    match key {
        "a" | "A" => Some("selectAll"),
        "z" | "Z" => moving("undo", "redo"),
        "y" | "Y" => Some("redo"),
        "ArrowLeft" => moving("moveWordLeft", "moveWordLeftAndModifySelection"),
        "ArrowRight" => moving("moveWordRight", "moveWordRightAndModifySelection"),
        "Backspace" => Some("deleteWordBackward"),
        "Delete" => Some("deleteWordForward"),
        "Home" => moving(
            "moveToBeginningOfDocument",
            "moveToBeginningOfDocumentAndModifySelection",
        ),
        "End" => moving(
            "moveToEndOfDocument",
            "moveToEndOfDocumentAndModifySelection",
        ),
        _ => None,
    }
}

pub(crate) fn key_event(input: &KeyInput) -> Value {
    let (code, number) = key_codes(&input.key);
    let shortcut = input.modifiers.control || input.modifiers.meta;
    let text = match input.text.as_deref() {
        _ if !input.down || shortcut => None,
        // Without it a form is not sent and a line not broken.
        None if input.key == "Enter" => Some("\r"),
        text => text.filter(|text| !text.is_empty()),
    };
    let kind = match (input.down, text) {
        (false, _) => "keyUp",
        (true, Some(_)) => "keyDown",
        (true, None) => "rawKeyDown",
    };
    let mut event = json!({
        "type": kind,
        "key": input.key,
        "code": code,
        "windowsVirtualKeyCode": number,
        "autoRepeat": input.repeat,
        "modifiers": modifier_bits(input.modifiers),
    });
    if let Some(event) = event.as_object_mut() {
        if let Some(text) = text {
            event.insert("text".into(), text.into());
            event.insert("unmodifiedText".into(), text.into());
        }
        if input.down
            && let Some(command) = editing_command(&input.key, input.modifiers)
        {
            event.insert("commands".into(), json!([command]));
        }
    }
    event
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(name: &str, text: Option<&str>, modifiers: Modifiers) -> Value {
        key_event(&KeyInput {
            down: true,
            key: name.into(),
            text: text.map(str::to_string),
            repeat: false,
            modifiers,
        })
    }

    const CONTROL: Modifiers = Modifiers {
        alt: false,
        control: true,
        meta: false,
        shift: false,
    };

    #[test]
    fn a_typed_letter_carries_its_text_and_codes() {
        let event = key("a", Some("a"), Modifiers::default());
        assert_eq!(event["type"], "keyDown");
        assert_eq!(event["code"], "KeyA");
        assert_eq!(event["windowsVirtualKeyCode"], 65);
        assert_eq!(event["text"], "a");
        let shifted = key(
            "!",
            Some("!"),
            Modifiers {
                shift: true,
                ..Modifiers::default()
            },
        );
        assert_eq!(shifted["code"], "Digit1");
        assert_eq!(shifted["windowsVirtualKeyCode"], 49);
        assert_eq!(shifted["modifiers"], 8);
        let accented = key("ă", Some("ă"), Modifiers::default());
        assert_eq!(accented["text"], "ă");
        assert_eq!(accented["windowsVirtualKeyCode"], 0);
    }

    #[test]
    fn enter_types_a_line_end_and_named_keys_have_codes() {
        let enter = key("Enter", None, Modifiers::default());
        assert_eq!(enter["type"], "keyDown");
        assert_eq!(enter["text"], "\r");
        for (name, code) in [
            ("Backspace", 8),
            ("Tab", 9),
            ("Escape", 27),
            ("ArrowLeft", 37),
            ("ArrowDown", 40),
            ("Delete", 46),
            ("F5", 116),
        ] {
            let event = key(name, None, Modifiers::default());
            assert_eq!(event["type"], "rawKeyDown", "{name}");
            assert_eq!(event["code"], name, "{name}");
            assert_eq!(event["windowsVirtualKeyCode"], code, "{name}");
        }
    }

    #[test]
    fn editing_shortcuts_send_their_command_and_no_text() {
        let select = key("a", Some("a"), CONTROL);
        assert_eq!(select["type"], "rawKeyDown");
        assert!(select.get("text").is_none());
        assert_eq!(select["commands"], json!(["selectAll"]));
        assert_eq!(select["modifiers"], 2);
        let shift_control = Modifiers {
            shift: true,
            ..CONTROL
        };
        assert_eq!(key("z", None, CONTROL)["commands"], json!(["undo"]));
        assert_eq!(key("Z", None, shift_control)["commands"], json!(["redo"]));
        assert_eq!(
            key("ArrowLeft", None, CONTROL)["commands"],
            json!(["moveWordLeft"])
        );
        assert_eq!(
            key("ArrowRight", None, shift_control)["commands"],
            json!(["moveWordRightAndModifySelection"])
        );
        assert_eq!(
            key("Backspace", None, CONTROL)["commands"],
            json!(["deleteWordBackward"])
        );
        assert!(
            key("a", Some("a"), Modifiers::default())
                .get("commands")
                .is_none()
        );
    }

    #[test]
    fn a_release_has_no_text() {
        let event = key_event(&KeyInput {
            down: false,
            key: "a".into(),
            text: Some("a".into()),
            repeat: false,
            modifiers: Modifiers::default(),
        });
        assert_eq!(event["type"], "keyUp");
        assert!(event.get("text").is_none());
    }

    #[test]
    fn a_position_is_scaled_to_the_view_and_a_scroll_is_not() {
        let press = mouse_event(
            &MouseInput {
                kind: MouseKind::Down,
                x: 10.,
                y: 20.,
                button: MouseButton::Right,
                buttons: 2,
                click_count: 1,
                modifiers: CONTROL,
            },
            2.,
        );
        assert_eq!(press["type"], "mousePressed");
        assert_eq!(
            (press["x"].as_f64(), press["y"].as_f64()),
            (Some(20.), Some(40.))
        );
        assert_eq!(press["button"], "right");
        assert_eq!(press["buttons"], 2);
        let wheel = wheel_event(
            &WheelInput {
                x: 1.,
                y: 2.,
                delta_x: 3.,
                delta_y: f64::NAN,
                modifiers: Modifiers::default(),
            },
            3.,
        );
        assert_eq!(wheel["type"], "mouseWheel");
        assert_eq!(wheel["x"].as_f64(), Some(3.));
        assert_eq!(wheel["deltaX"].as_f64(), Some(3.));
        assert_eq!(wheel["deltaY"].as_f64(), Some(0.));
    }
}
