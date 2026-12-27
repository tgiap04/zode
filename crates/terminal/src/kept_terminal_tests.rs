use futures::channel::mpsc::UnboundedReceiver;
use gpui::{AppContext as _, Entity, TestAppContext};
use settings::{AlternateScroll, SettingsStore};
use util::paths::PathStyle;

use crate::{
    KeptTerminal, LocalProcess, RemoteBackedOptions, RemoteTerminalCommand, Terminal,
    TerminalBuilder, terminal_settings::CursorShape,
};

fn kept_terminal(
    awaits_tab: bool,
    cx: &mut TestAppContext,
) -> (Entity<Terminal>, UnboundedReceiver<RemoteTerminalCommand>) {
    cx.update(|cx| {
        let settings_store = SettingsStore::test(cx);
        cx.set_global(settings_store);
    });
    let (commands, sent) = futures::channel::mpsc::unbounded();
    let options = RemoteBackedOptions {
        local_process: Some(LocalProcess {
            pid: std::process::id(),
            working_directory: Some("/started/in".into()),
            kept: Some(KeptTerminal {
                id: "kept".into(),
                shell_program: "/bin/zsh".into(),
                foreground: None,
                awaits_tab,
            }),
            ..LocalProcess::default()
        }),
        ..RemoteBackedOptions::default()
    };
    let terminal = cx.new(|cx| {
        let builder = TerminalBuilder::new_remote_backed(
            commands,
            options,
            CursorShape::default(),
            AlternateScroll::On,
            None,
            0,
            cx.background_executor(),
            PathStyle::local(),
        );
        builder.expect("a terminal").subscribe(cx)
    });
    (terminal, sent)
}

fn received(sent: &mut UnboundedReceiver<RemoteTerminalCommand>) -> Vec<RemoteTerminalCommand> {
    std::iter::from_fn(|| sent.try_recv().ok()).collect()
}

/// A program that wrote for a wide screen and then for a narrow one is drawn
/// again as it was, and is told of neither size, both of which it has had.
#[gpui::test]
fn what_is_replayed_wraps_as_it_did(cx: &mut TestAppContext) {
    let (terminal, mut sent) = kept_terminal(false, cx);
    terminal.update(cx, |terminal, cx| {
        terminal.replay_size(20, 5);
        // The cursor goes to the last column, which only that width has there.
        terminal.replay_output(b"\x1b[999Cx\r\nwide\r\n", cx);
        let columns = terminal.last_content.terminal_bounds.num_columns();
        assert_eq!(columns, 20);
        terminal.replay_size(10, 5);
        terminal.replay_output(b"\x1b[999Cy", cx);
        let bounds = terminal.last_content.terminal_bounds;
        assert_eq!((bounds.num_columns(), bounds.num_lines()), (10, 5));
        assert!(
            terminal
                .get_content()
                .contains(&format!("{}y", " ".repeat(9)))
        );
    });
    assert_eq!(received(&mut sent), []);
}

#[gpui::test]
fn its_folder_and_program_are_those_of_what_runs_in_it(cx: &mut TestAppContext) {
    let (terminal, _sent) = kept_terminal(false, cx);
    terminal.read_with(cx, |terminal, _| {
        assert_eq!(terminal.working_directory(), Some("/started/in".into()));
        assert!(terminal.foreground_process().is_none());
    });
    cx.executor().allow_parking();
    terminal.update(cx, |terminal, cx| {
        terminal.kept_foreground_changed(std::process::id(), cx)
    });
    cx.run_until_parked();
    terminal.read_with(cx, |terminal, _| {
        assert_eq!(
            terminal.working_directory(),
            Some(std::env::current_dir().expect("a folder"))
        );
        assert!(terminal.foreground_process().is_some());
        assert_ne!(terminal.title(true), "Terminal");
    });
}

/// Nobody would ever end one whose tab was closed before it was there.
#[gpui::test]
fn one_that_never_got_its_tab_is_ended(cx: &mut TestAppContext) {
    let (terminal, mut sent) = kept_terminal(true, cx);
    drop(terminal);
    cx.update(|_| {});
    assert_eq!(received(&mut sent), [RemoteTerminalCommand::Close]);

    let (terminal, mut sent) = kept_terminal(true, cx);
    terminal.update(cx, |terminal, _| terminal.has_tab());
    drop(terminal);
    cx.update(|_| {});
    assert_eq!(received(&mut sent), []);
}

#[gpui::test]
fn a_line_of_zodes_own_stands_alone(cx: &mut TestAppContext) {
    let (terminal, _sent) = kept_terminal(false, cx);
    terminal.update(cx, |terminal, cx| {
        terminal.say("first", cx);
        terminal.feed_remote_output(b"$ ", cx);
        terminal.say("second", cx);
        let content = terminal.get_content();
        let lines: Vec<_> = content.lines().map(str::trim_end).collect();
        assert_eq!(&lines[..3], ["[first]", "$", "[second]"], "{content}");
    });
}

/// Or a tab that comes back draws it in the modes the user took it out of.
#[gpui::test]
fn a_reset_is_told_to_whoever_keeps_the_terminal(cx: &mut TestAppContext) {
    let stuck: &[u8] = b"$ \x1b[?1049h\x1b[?1000h\x1b[?2004h";
    let (terminal, mut sent) = kept_terminal(false, cx);
    terminal.update(cx, |terminal, cx| {
        terminal.feed_remote_output(stuck, cx);
        terminal.reset_modes(cx);
    });
    let resets: Vec<Vec<u8>> = received(&mut sent)
        .into_iter()
        .map(|command| match command {
            RemoteTerminalCommand::Reset(bytes) => bytes,
            command => panic!("sent to the program: {command:?}"),
        })
        .collect();
    assert_eq!(resets.len(), 1);
    let mode_after_reset = terminal.read_with(cx, |terminal, _| terminal.last_content.mode);

    let (again, _sent) = kept_terminal(false, cx);
    again.update(cx, |terminal, cx| {
        terminal.replay_output(stuck, cx);
        terminal.replay_output(&resets.concat(), cx);
        assert_eq!(*terminal.term.lock().mode(), mode_after_reset);
    });
}

/// As a terminal brought back is: drawn before there is anything to show it.
#[gpui::test]
fn what_is_replayed_as_it_is_built_is_not_answered(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let settings_store = SettingsStore::test(cx);
        cx.set_global(settings_store);
    });
    let (commands, mut sent) = futures::channel::mpsc::unbounded();
    let mut builder = cx.update(|cx| {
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
        .expect("a terminal")
    });
    builder.replay_size(40, 5);
    // A question, a bell, and an update the program had not closed yet.
    builder.replay_output(b"asked\x1b[6n\x1b[c\x07\r\n\x1b[?2026hhalf");
    let terminal = cx.new(|cx| builder.subscribe(cx));
    cx.run_until_parked();
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(1));
    cx.run_until_parked();

    assert_eq!(received(&mut sent), []);
    terminal.read_with(cx, |terminal, _| {
        let content = terminal.get_content();
        assert!(content.contains("asked"), "{content:?}");
        assert!(content.contains("half"), "held back for ever: {content:?}");
    });
}
