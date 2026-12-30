//! A terminal of a notebook holds the lines on screen and no more. What was
//! printed is kept as text beside it: it is what gets copied, and what the box
//! scrolls through.

use std::{borrow::Cow, rc::Rc};

use alacritty_terminal::grid::Scroll;

use super::*;
use crate::outputs::limits::{append_to_stream, end_of_text};

/// The most lines that can be scrolled back over. Each takes 3 KB.
const MAX_SCROLLED_LINES: usize = 10_000;

/// Reads printed text from where it is held already, for as long as it is there.
pub(crate) type ReadText = Rc<dyn for<'a> Fn(&'a App) -> Option<Cow<'a, str>>>;

pub(crate) fn read_text(
    read: impl for<'a> Fn(&'a App) -> Option<Cow<'a, str>> + 'static,
) -> ReadText {
    Rc::new(read)
}

enum Text {
    Held(String),
    /// Read from what a cell keeps for the file, so that it is not held twice.
    Stored(ReadText),
}

impl Text {
    fn read<'a>(&'a self, cx: &'a App) -> Cow<'a, str> {
        match self {
            Text::Held(text) => Cow::Borrowed(text),
            Text::Stored(read) => read(cx).unwrap_or_default(),
        }
    }
}

pub(super) struct Printed {
    text: Text,
    /// The terminal that is looked at in place of the screen. It is there only
    /// while the box is away from its end.
    history: Option<History>,
    /// The rows and columns of a box that turned out to have nothing above it,
    /// which is not worth finding out again for each turn of the wheel.
    nothing_above: Option<(usize, usize)>,
    /// The part of a line that the wheel has turned so far.
    turned: Pixels,
    #[cfg(test)]
    pub(super) builds: usize,
}

struct History {
    terminal: Term<VoidListener>,
    parser: Processor,
    /// What is scrolled through is text that nobody watches go by, so it is read
    /// as text from a file is, whoever sent it.
    filter: SavedTextFilter,
}

impl History {
    fn append(&mut self, text: &str) {
        let mut kept = String::with_capacity(text.len());
        self.filter.filter(text, &mut kept);
        TerminalOutput::advance(&mut self.parser, &mut self.terminal, &kept);
    }
}

impl Printed {
    pub(super) fn new(text: &str) -> Self {
        Self {
            text: Text::Held(text.to_string()),
            history: None,
            nothing_above: None,
            turned: Pixels::ZERO,
            #[cfg(test)]
            builds: 0,
        }
    }

    /// Lets go of the text held here if `read` gives the same, which is `stored`.
    pub(super) fn share(&mut self, stored: &str, read: ReadText) {
        if matches!(&self.text, Text::Held(held) if held == stored) {
            self.text = Text::Stored(read);
        }
    }

    pub(super) fn append(&mut self, text: &str) {
        // Text that is read from elsewhere has been added to there.
        if let Text::Held(held) = &mut self.text {
            append_to_stream(held, text);
        }
        if let Some(history) = &mut self.history {
            history.append(text);
        }
        self.nothing_above = None;
    }

    /// The bytes of text held here.
    #[cfg(test)]
    pub(super) fn held_bytes(&self) -> usize {
        match &self.text {
            Text::Held(text) => text.len(),
            Text::Stored(_) => 0,
        }
    }

    /// The text as it was printed.
    pub(super) fn text<'a>(&'a self, cx: &'a App) -> Cow<'a, str> {
        self.text.read(cx)
    }

    pub(super) fn scrolled(&self) -> Option<&Term<VoidListener>> {
        self.history.as_ref().map(|history| &history.terminal)
    }

    /// Turns the box by `by`, towards the beginning if that is positive. Says
    /// whether the box could move, in which case the wheel is its own.
    pub(super) fn scroll(&mut self, by: Pixels, size: &terminal::TerminalBounds, cx: &App) -> bool {
        let box_size = (size.num_lines(), size.num_columns());
        let is_at_rest = self.history.is_none();
        if by == Pixels::ZERO
            || (is_at_rest && (by < Pixels::ZERO || self.nothing_above == Some(box_size)))
        {
            return false;
        }
        let history = match &mut self.history {
            Some(history) => history,
            history @ None => {
                let mut new_history = History {
                    terminal: TerminalOutput::terminal(MAX_SCROLLED_LINES, size),
                    parser: Processor::new(),
                    filter: SavedTextFilter::default(),
                };
                new_history.append(end_of_text(&self.text.read(cx)).0);
                #[cfg(test)]
                {
                    self.builds += 1;
                }
                history.insert(new_history)
            }
        };

        let offset = history.terminal.grid().display_offset();
        let history_size = history.terminal.grid().history_size();
        if history_size == 0 {
            self.nothing_above = Some(box_size);
        }
        let can_move = if by > Pixels::ZERO {
            offset < history_size
        } else {
            offset > 0
        };
        if can_move {
            self.turned += by;
            let lines = (self.turned / size.line_height) as i32;
            self.turned -= size.line_height * lines as f32;
            history.terminal.scroll_display(Scroll::Delta(lines));
        }
        // Back at its end, the box shows its screen again.
        let is_at_end = history.terminal.grid().display_offset() == 0;
        if is_at_end && (by < Pixels::ZERO || !can_move) {
            self.history = None;
        }
        can_move
    }
}

/// What a terminal would end up showing of `text`, without its colours, however
/// many lines that is.
pub(super) fn plain_text(text: &str) -> String {
    let mut kept = String::with_capacity(text.len());
    SavedTextFilter::default().filter(text, &mut kept);

    let mut plain = String::with_capacity(kept.len());
    for line in kept.split_inclusive('\n') {
        let (line, end) = match line.strip_suffix('\n') {
            Some(line) => (line, "\n"),
            None => (line, ""),
        };
        if line.contains(['\r', '\x08', '\x1b']) {
            write_over(line, &mut plain);
        } else {
            plain.push_str(line);
        }
        plain.push_str(end);
    }
    plain
}

/// Writes a line as its carriage returns and backspaces leave it.
fn write_over(line: &str, plain: &mut String) {
    let mut shown: Vec<char> = Vec::new();
    let mut column = 0usize;
    let mut characters = line.chars();
    while let Some(character) = characters.next() {
        match character {
            // Only sequences that set colours, which end with `m`, and those that
            // erase part of a line, which end with `K`, are left.
            '\x1b' => {
                let mut last_parameter = None;
                for character in characters.by_ref() {
                    match character {
                        'm' => break,
                        'K' => {
                            erase(&mut shown, column, last_parameter);
                            break;
                        }
                        _ => last_parameter = Some(character),
                    }
                }
            }
            '\r' => column = 0,
            '\x08' => column = column.saturating_sub(1),
            character => {
                // Erasing can leave the cursor beyond the end of what is shown.
                if column > shown.len() {
                    shown.resize(column, ' ');
                }
                match shown.get_mut(column) {
                    Some(written) => *written = character,
                    None => shown.push(character),
                }
                column += 1;
            }
        }
    }
    plain.extend(shown);
}

/// Erases as `ESC [ … K` does, with the cursor at `column`: up to the end of the
/// line, from its beginning, or all of it.
fn erase(shown: &mut Vec<char>, column: usize, parameter: Option<char>) {
    match parameter {
        Some('1') => shown
            .iter_mut()
            .take(column.saturating_add(1))
            .for_each(|character| *character = ' '),
        Some('2') => shown.clear(),
        _ => shown.truncate(column),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::outputs::limits::MAX_STREAM_TEXT_LENGTH;

    #[gpui::test]
    fn test_printed_text_held_by_a_terminal_stops_growing(cx: &mut gpui::TestAppContext) {
        let mut printed = Printed::new("the first line\n");
        let chunk = "a line of the log\n".repeat(64 * 1024);
        for _ in 0..10 {
            printed.append(&chunk);
        }
        printed.append("the result\n");

        assert!(
            printed.held_bytes() <= MAX_STREAM_TEXT_LENGTH,
            "{}",
            printed.held_bytes()
        );
        cx.update(|cx| {
            let text = printed.text(cx);
            assert!(text.starts_with("a line of the log\n"));
            assert!(text.ends_with("the result\n"));
        });
    }
}
