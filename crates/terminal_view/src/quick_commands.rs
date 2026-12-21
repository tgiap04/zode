//! The terminal panel's quick commands menu: commands from the user's
//! `terminal` settings, typed into the terminal in front on a click.

use gpui::{App, Entity};
use settings::{QuickCommand, Settings as _};
use terminal::{Terminal, terminal_settings::TerminalSettings};

pub(crate) fn quick_commands(cx: &App) -> Vec<QuickCommand> {
    TerminalSettings::get_global(cx).quick_commands.clone()
}

/// Types `command` into `terminal`.
pub(crate) fn run_quick_command(terminal: &Entity<Terminal>, command: &QuickCommand, cx: &mut App) {
    let text = typeable_text(&command.command);
    terminal.update(cx, |terminal, _| {
        // A command of several lines goes as one paste, so a shell that
        // brackets pastes does not run each line as it arrives.
        if text.contains('\n') {
            terminal.paste(&text);
        } else {
            terminal.input(text.into_bytes());
        }
        if command.submit {
            terminal.input(b"\r".to_vec());
        }
    });
}

/// `command` without the control characters that would act as keys -- a
/// carriage return would press Enter despite `submit: false`, and escape
/// sequences or Ctrl-C would drive the shell instead of being typed. Tabs and
/// line breaks stay, the latter so several lines still go as one paste.
fn typeable_text(command: &str) -> String {
    command
        .chars()
        .filter(|character| *character == '\t' || *character == '\n' || !character.is_control())
        .collect()
}

#[cfg(test)]
mod tests {
    use gpui::{AppContext as _, TestAppContext};
    use settings::QuickCommand;
    use terminal::{Terminal, TerminalBuilder};
    use util::paths::PathStyle;

    use super::run_quick_command;

    fn typed(command: &str, submit: bool, cx: &mut TestAppContext) -> Vec<Vec<u8>> {
        let terminal = cx.new(|cx| {
            TerminalBuilder::new_display_only(
                terminal::terminal_settings::CursorShape::default(),
                terminal::terminal_settings::AlternateScroll::On,
                None,
                0,
                cx.background_executor(),
                PathStyle::local(),
            )
            .expect("a display-only terminal")
            .subscribe(cx)
        });
        let command = QuickCommand {
            label: "Label".to_string(),
            command: command.to_string(),
            submit,
        };
        cx.update(|cx| run_quick_command(&terminal, &command, cx));
        terminal.update(cx, |terminal: &mut Terminal, _| terminal.take_input_log())
    }

    #[gpui::test]
    fn a_submitted_command_is_typed_then_entered(cx: &mut TestAppContext) {
        assert_eq!(
            typed("cargo test", true, cx),
            vec![b"cargo test".to_vec(), b"\r".to_vec()]
        );
    }

    #[gpui::test]
    fn an_unsubmitted_command_cannot_press_enter_itself(cx: &mut TestAppContext) {
        assert_eq!(
            typed("rm -rf build\r\x1b[A\x03\x7f\u{9b}x\tdone", false, cx),
            vec![b"rm -rf build[Ax\tdone".to_vec()]
        );
    }

    #[gpui::test]
    fn a_command_of_several_lines_goes_as_one_paste(cx: &mut TestAppContext) {
        assert_eq!(
            typed("echo one\r\n\x04echo two", false, cx),
            vec![b"echo one\recho two".to_vec()]
        );
    }
}
