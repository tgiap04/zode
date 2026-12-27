//! What a program that asks for the kitty keyboard protocol changes in a
//! terminal.

use std::borrow::Cow;

use alacritty_terminal::{
    term::TermMode,
    vte::ansi::{Processor, StdSyncHandler},
};
use gpui::{Context, Keystroke};
use settings::Settings as _;

use crate::{
    Event, RemoteTerminalCommand, Terminal, TerminalType,
    mappings::{
        keys::to_esc_str,
        kitty_keys::{self, KeyEventKind},
    },
    terminal_settings::{AlternateScroll, TerminalSettings},
};

const ESCAPE: u8 = 0x1b;
const CANCEL: u8 = 0x18;
const SUBSTITUTE: u8 = 0x1a;
/// No program needs more to say which of five things it wants.
const MAX_PARAMETER_BYTES: usize = 32;
/// More keys than a hand holds down.
const MAX_PRESSED_KEYS: usize = 16;

/// What a program writes to the emulator to give back what it asked of it.
const RESET_MODES: &[u8] = concat!(
    // Keyboard requests are kept for each screen apart: this one's, then out of
    // the alternate screen, whose own are cleared by a visit, then the primary.
    "\x1b[<65535u\x1b[?1049l",
    "\x1b[?1049h\x1b[<65535u\x1b[?1049l\x1b[<65535u",
    // Mouse and focus reports, bracketed paste.
    "\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1005l\x1b[?1006l\x1b[?1004l\x1b[?2004l",
    // Cursor keys, keypad, origin, wrapping, a hidden cursor, insert, newline.
    "\x1b[?1l\x1b>\x1b[?6l\x1b[?7h\x1b[?25h\x1b[4l\x1b[20l",
    // The scrolling region, without moving the cursor.
    "\x1b7\x1b[r\x1b8",
    // Colours and attributes, character sets, cursor shape.
    "\x1b[0m\x1b(B\x1b)B\x0f\x1b[0 q",
)
.as_bytes();

/// Keeps a program from crashing the terminal with keyboard protocol requests.
///
/// When the emulator's stack of them is full it drops the oldest entry of the
/// stack of window titles instead of its own, and panics if that one is empty.
/// So each push is made between saving the title and restoring it, which leaves
/// one to drop.
#[derive(Default)]
pub(crate) struct KeyboardPushGuard {
    state: GuardState,
    parameters: Vec<u8>,
    parameters_overflowed: bool,
}

#[derive(Default)]
enum GuardState {
    #[default]
    Ground,
    Escape,
    ControlSequence,
}

impl KeyboardPushGuard {
    /// What the parser is to be handed for `input`. Chunks may end anywhere.
    pub(crate) fn feed<'a>(&mut self, input: &'a [u8]) -> Cow<'a, [u8]> {
        let mut guarded = Vec::new();
        let mut copied = 0;
        let mut index = 0;
        while let Some(&byte) = input.get(index) {
            match self.state {
                GuardState::Ground => {
                    // Most output has no escape at all: skip to the next one.
                    let Some(found) = input
                        .get(index..)
                        .and_then(|rest| rest.iter().position(|byte| *byte == ESCAPE))
                    else {
                        break;
                    };
                    index += found;
                    self.state = GuardState::Escape;
                }
                // As the parser reads them: control characters inside a
                // sequence are carried out and do not end it.
                _ if byte == ESCAPE => self.state = GuardState::Escape,
                _ if byte == CANCEL || byte == SUBSTITUTE => self.state = GuardState::Ground,
                _ if byte < 0x20 || byte >= 0x7f => {}
                GuardState::Escape if byte == b'[' => {
                    self.parameters.clear();
                    self.parameters_overflowed = false;
                    self.state = GuardState::ControlSequence;
                }
                GuardState::Escape => self.state = GuardState::Ground,
                GuardState::ControlSequence if byte < 0x40 => {
                    if self.parameters.len() < MAX_PARAMETER_BYTES {
                        self.parameters.push(byte);
                    } else {
                        self.parameters_overflowed = true;
                    }
                }
                GuardState::ControlSequence => {
                    self.state = GuardState::Ground;
                    if byte == b'u' && self.parameters.first() == Some(&b'>') {
                        guarded.extend_from_slice(input.get(copied..index).unwrap_or_default());
                        // Drops the sequence the parser has so far, to send it
                        // again between the two that keep a title to drop. One
                        // too long to hold is not sent at all.
                        guarded.push(CANCEL);
                        if !self.parameters_overflowed {
                            guarded.extend_from_slice(b"\x1b[22t\x1b[");
                            guarded.extend_from_slice(&self.parameters);
                            guarded.extend_from_slice(b"u\x1b[23t");
                        }
                        copied = index + 1;
                    }
                }
            }
            index += 1;
        }
        if copied == 0 {
            return Cow::Borrowed(input);
        }
        guarded.extend_from_slice(input.get(copied..).unwrap_or_default());
        Cow::Owned(guarded)
    }
}

impl Terminal {
    /// Sends what a key being pressed, or held down, means to the program.
    /// Returns false when the key is left to type its own text.
    pub fn try_key_press(
        &mut self,
        keystroke: &Keystroke,
        repeated: bool,
        option_as_meta: bool,
    ) -> bool {
        if self.vi_mode_enabled {
            self.vi_motion(keystroke);
            return true;
        }

        let mode = self.last_content.mode;
        // Zode's own shortcuts are not reported, when let go either.
        if mode.contains(TermMode::REPORT_EVENT_TYPES) && !keystroke.modifiers.platform {
            self.note_pressed(&keystroke.key);
        }
        let plain = to_esc_str(keystroke, &mode, option_as_meta).map(bytes);
        let kind = if repeated {
            KeyEventKind::Repeat
        } else {
            KeyEventKind::Press
        };
        match kitty_keys::encode(keystroke, kind, &mode, option_as_meta) {
            Some(sequence) => {
                // What follows the user's typing is told what the key means,
                // which is what it would have typed without the protocol.
                let meaning = plain.or_else(|| typed_text(keystroke));
                self.send_input(Cow::Owned(sequence.into_bytes()), meaning);
                true
            }
            None => match plain {
                Some(plain) => {
                    self.input(plain);
                    true
                }
                None => false,
            },
        }
    }

    /// Sends Escape as the program asked for it, whatever mode the user has the
    /// terminal in: a bare one can be taken for the start of another key.
    pub fn send_escape(&mut self) {
        let escape = Keystroke {
            key: "escape".into(),
            ..Keystroke::default()
        };
        let mode = self.last_content.mode;
        match kitty_keys::encode(&escape, KeyEventKind::Press, &mode, false) {
            Some(sequence) => self.send_input(
                sequence.into_bytes().into(),
                Some(b"\x1b".as_slice().into()),
            ),
            None => self.input(b"\x1b".as_slice()),
        }
    }

    /// Tells the program a key was let go, if it asked to be told and was told
    /// of the press.
    pub fn release_key(&mut self, keystroke: &Keystroke, option_as_meta: bool) {
        let Some(index) = self
            .pressed_keys
            .iter()
            .position(|pressed| *pressed == keystroke.key)
        else {
            return;
        };
        self.pressed_keys.remove(index);
        let release = kitty_keys::encode(
            keystroke,
            KeyEventKind::Release,
            &self.last_content.mode,
            option_as_meta,
        );
        if let Some(release) = release {
            self.write_to_pty(release.into_bytes());
        }
    }

    /// Takes the terminal out of the modes a program left it in: mouse
    /// reporting, bracketed paste, the alternate screen, keyboard encodings.
    /// Nothing is sent to the program, and the scrollback stays. Whoever keeps
    /// the terminal running is told, to replay it in the same modes.
    pub fn reset_modes(&mut self, cx: &mut Context<Self>) {
        self.pressed_keys.clear();
        let alternate_scroll: &[u8] = match TerminalSettings::get_global(cx).alternate_scroll {
            AlternateScroll::On => b"\x1b[?1007h",
            AlternateScroll::Off => b"\x1b[?1007l",
        };
        {
            let mut term = self.term.lock();
            let mut processor = Processor::<StdSyncHandler>::new();
            for bytes in [RESET_MODES, alternate_scroll] {
                // A terminal being watched elsewhere is reset there too.
                self.remote_tap_slot.observe(bytes);
                processor.advance(&mut *term, bytes);
            }
            self.last_content.mode = *term.mode();
        }
        if self.kept_id().is_some()
            && let TerminalType::RemoteBacked { commands } = &self.terminal_type
        {
            let reset = [RESET_MODES, alternate_scroll].concat();
            self.send_remote_command(commands, RemoteTerminalCommand::Reset(reset));
        }
        cx.emit(Event::Wakeup);
    }

    fn note_pressed(&mut self, key: &str) {
        if self.pressed_keys.iter().any(|pressed| pressed == key) {
            return;
        }
        if self.pressed_keys.len() >= MAX_PRESSED_KEYS {
            self.pressed_keys.remove(0);
        }
        self.pressed_keys.push(key.to_string());
    }
}

fn bytes(text: Cow<'static, str>) -> Cow<'static, [u8]> {
    match text {
        Cow::Borrowed(text) => Cow::Borrowed(text.as_bytes()),
        Cow::Owned(text) => Cow::Owned(text.into_bytes()),
    }
}

fn typed_text(keystroke: &Keystroke) -> Option<Cow<'static, [u8]>> {
    if keystroke.modifiers.control || keystroke.modifiers.alt {
        return None;
    }
    let typed = keystroke.key_char.as_ref()?;
    Some(Cow::Owned(typed.clone().into_bytes()))
}

#[cfg(test)]
#[path = "keyboard_protocol_tests.rs"]
mod tests;
