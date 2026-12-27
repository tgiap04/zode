use alacritty_terminal::term::TermMode;
use futures::channel::mpsc::UnboundedReceiver;
use gpui::{AppContext as _, Entity, Keystroke, TestAppContext, VisualTestContext};
use settings::SettingsStore;
use util::paths::PathStyle;

use crate::{
    RemoteBackedOptions, RemoteTerminalCommand, Terminal, TerminalBuilder, UnsentInput,
    terminal_settings::{AlternateScroll, CursorShape},
};

struct Fixture<'a> {
    terminal: Entity<Terminal>,
    sent: UnboundedReceiver<RemoteTerminalCommand>,
    cx: &'a mut VisualTestContext,
}

impl Fixture<'_> {
    /// What the program writes, and the frame that follows it.
    fn program_writes(&mut self, bytes: &[u8]) {
        self.terminal.update_in(self.cx, |terminal, window, cx| {
            terminal.feed_remote_output(bytes, cx);
            terminal.sync(window, cx);
        });
        self.cx.run_until_parked();
    }

    fn press(&mut self, keys: &str, repeated: bool) -> bool {
        let keystroke = typed(keys);
        self.terminal.update(self.cx, |terminal, _| {
            terminal.try_key_press(&keystroke, repeated, false)
        })
    }

    fn release(&mut self, keys: &str) {
        let keystroke = typed(keys);
        self.terminal.update(self.cx, |terminal, _| {
            terminal.release_key(&keystroke, false)
        });
    }

    /// What has reached the program since last asked.
    fn received(&mut self) -> Vec<String> {
        std::iter::from_fn(|| self.sent.try_recv().ok())
            .filter_map(|command| match command {
                RemoteTerminalCommand::Input(bytes) => {
                    Some(String::from_utf8_lossy(&bytes).into_owned())
                }
                _ => None,
            })
            .collect()
    }

    fn unsent_input(&mut self) -> UnsentInput {
        self.terminal
            .read_with(self.cx, |terminal, _| terminal.unsent_input())
    }
}

fn typed(keys: &str) -> Keystroke {
    let mut keystroke = Keystroke::parse(keys).unwrap();
    if keystroke.key.len() == 1 && !keystroke.modifiers.control && !keystroke.modifiers.alt {
        keystroke.key_char = Some(keystroke.key.clone());
    }
    keystroke
}

fn fixture(cx: &mut TestAppContext) -> Fixture<'_> {
    cx.update(|cx| {
        let settings_store = SettingsStore::test(cx);
        cx.set_global(settings_store);
    });
    let cx = cx.add_empty_window();
    let (commands, sent) = futures::channel::mpsc::unbounded();
    let terminal = cx.new(|cx| {
        TerminalBuilder::new_remote_backed(
            commands,
            RemoteBackedOptions::default(),
            CursorShape::default(),
            AlternateScroll::On,
            None,
            0,
            cx.background_executor(),
            PathStyle::local(),
        )
        .expect("a remote-backed terminal")
        .subscribe(cx)
    });
    Fixture { terminal, sent, cx }
}

#[gpui::test]
fn a_program_that_did_not_ask_is_sent_what_it_always_was(cx: &mut TestAppContext) {
    let mut fixture = fixture(cx);
    fixture.program_writes(b"$ ");
    for keys in ["escape", "ctrl-c", "shift-enter", "up"] {
        assert!(fixture.press(keys, false), "{keys}");
        fixture.release(keys);
    }
    assert!(!fixture.press("a", false), "left to type itself");
    fixture.release("a");
    assert_eq!(fixture.received(), ["\x1b", "\x03", "\n", "\x1b[A"]);
}

#[gpui::test]
fn a_program_that_asks_is_answered_and_sent_the_protocols_sequences(cx: &mut TestAppContext) {
    let mut fixture = fixture(cx);
    fixture.program_writes(b"\x1b[>1u\x1b[?u");
    assert_eq!(fixture.received(), ["\x1b[?1u"]);

    assert!(fixture.press("ctrl-c", false));
    assert!(fixture.press("escape", false));
    assert!(fixture.press("enter", false));
    fixture.release("ctrl-c");
    assert_eq!(fixture.received(), ["\x1b[99;5u", "\x1b[27u", "\r"]);

    fixture.program_writes(b"\x1b[<u");
    assert!(fixture.press("ctrl-c", false));
    assert_eq!(fixture.received(), ["\x03"]);
}

#[gpui::test]
fn an_escape_zode_sends_is_encoded_as_the_program_asked(cx: &mut TestAppContext) {
    let mut fixture = fixture(cx);
    let escape = |fixture: &mut Fixture| {
        fixture
            .terminal
            .update(fixture.cx, |terminal, _| terminal.send_escape());
        fixture.received()
    };
    assert_eq!(escape(&mut fixture), ["\x1b"]);
    fixture.program_writes(b"\x1b[>1u");
    assert_eq!(escape(&mut fixture), ["\x1b[27u"]);
}

#[gpui::test]
fn releases_are_sent_only_for_keys_the_terminal_saw_pressed(cx: &mut TestAppContext) {
    let mut fixture = fixture(cx);
    fixture.program_writes(b"\x1b[>3u");

    // Pressed elsewhere: what a shortcut or another view took.
    fixture.release("a");
    assert_eq!(fixture.received(), Vec::<String>::new());

    assert!(!fixture.press("a", false));
    fixture.release("a");
    fixture.release("a");
    assert_eq!(fixture.received(), ["\x1b[97;1:3u"]);

    assert!(fixture.press("up", false));
    assert!(fixture.press("up", true));
    fixture.release("up");
    assert_eq!(fixture.received(), ["\x1b[A", "\x1b[1;1:2A", "\x1b[1;1:3A"]);

    // With the platform key let go first, the key would look like a plain one.
    fixture.press("cmd-space", false);
    fixture.release("space");
    assert_eq!(fixture.received(), Vec::<String>::new());

    // A key held while the terminal loses the focus is let go elsewhere.
    fixture.press("up", false);
    fixture
        .terminal
        .update(fixture.cx, |terminal, _| terminal.focus_out());
    fixture.release("up");
    assert_eq!(fixture.received(), ["\x1b[A"]);
}

#[gpui::test]
fn what_was_typed_is_followed_with_the_protocol_on(cx: &mut TestAppContext) {
    let mut fixture = fixture(cx);
    fixture.program_writes(b"\x1b[>9u");

    assert!(fixture.press("a", false));
    assert!(fixture.press("shift-b", false));
    assert_eq!(fixture.received(), ["\x1b[97u", "\x1b[98;2u"]);
    assert_eq!(fixture.unsent_input(), UnsentInput::Characters(2));

    assert!(fixture.press("backspace", false));
    assert_eq!(fixture.unsent_input(), UnsentInput::Characters(1));

    assert!(fixture.press("enter", false));
    assert_eq!(fixture.unsent_input(), UnsentInput::Characters(0));
}

#[gpui::test]
fn a_flood_of_keyboard_pushes_does_not_bring_the_terminal_down(cx: &mut TestAppContext) {
    let mut fixture = fixture(cx);
    let pushes = b"\x1b[>1u".repeat(5000);
    // Cut mid-sequence, as output arrives.
    for chunk in pushes.chunks(7) {
        fixture.terminal.update(fixture.cx, |terminal, cx| {
            terminal.feed_remote_output(chunk, cx)
        });
    }
    // One with the title stack emptied by the program, and controls inside it.
    fixture.program_writes(b"\x1b[23t\x1b\n[>\r1u\x1b[?u");
    assert_eq!(fixture.received(), ["\x1b[?1u"]);
}

#[gpui::test]
fn reset_leaves_every_stuck_mode_and_keeps_the_scrollback(cx: &mut TestAppContext) {
    let mut fixture = fixture(cx);
    let history: String = (0..200).map(|line| format!("kept {line}\r\n")).collect();
    fixture.program_writes(history.as_bytes());
    let lines_before = fixture
        .terminal
        .read_with(fixture.cx, |terminal, _| terminal.total_lines());
    // A program that sets everything on both screens, then dies.
    fixture.program_writes(
        b"\x1b[>1u\x1b[?1049h\x1b[>31u\x1b[?1000h\x1b[?1003h\x1b[?1006h\x1b[?1004h\x1b[?2004h\
          \x1b[?1h\x1b=\x1b[?25l\x1b[?7l\x1b[4h\x1b[?1007l\x1b[3;5rgarbage",
    );
    fixture.received();
    let mode = |fixture: &mut Fixture| {
        fixture
            .terminal
            .read_with(fixture.cx, |terminal, _| terminal.last_content.mode)
    };
    assert!(mode(&mut fixture).contains(TermMode::ALT_SCREEN | TermMode::MOUSE_MOTION));

    fixture
        .terminal
        .update(fixture.cx, |terminal, cx| terminal.reset_modes(cx));

    let after = mode(&mut fixture);
    assert_eq!(after, TermMode::default(), "as a new terminal is");
    fixture.terminal.read_with(fixture.cx, |terminal, _| {
        assert_eq!(terminal.total_lines(), lines_before);
        let content = terminal.get_content();
        assert!(content.contains("kept 0\n"), "scrollback is kept");
        assert!(!content.contains("garbage"), "that was the other screen");
    });
    assert_eq!(
        fixture.received(),
        Vec::<String>::new(),
        "nothing is typed at the program"
    );
    assert!(fixture.press("ctrl-c", false));
    assert!(fixture.press("up", false));
    assert_eq!(fixture.received(), ["\x03", "\x1b[A"]);

    // Neither screen keeps a request for later.
    fixture.program_writes(b"\x1b[?u\x1b[?1049h\x1b[?u");
    assert_eq!(fixture.received(), ["\x1b[?0u", "\x1b[?0u"]);
}
