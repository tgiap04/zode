//! # Plain Text Output
//!
//! This module provides functionality for rendering plain text output in a terminal-like format.
//! It uses the Alacritty terminal emulator backend to process and display text, supporting
//! ANSI escape sequences for formatting, colors, and other terminal features.
//!
//! The main component of this module is the `TerminalOutput` struct, which handles the parsing
//! and rendering of text input, simulating a basic terminal environment within REPL output.
//!
//! This module is used for displaying:
//!
//! - Standard output (stdout)
//! - Standard error (stderr)
//! - Plain text content
//! - Error tracebacks
//!

use alacritty_terminal::{
    Term,
    event::VoidListener,
    grid::Dimensions as _,
    index::{Column, Line, Point},
    term::{
        Config,
        cell::{Cell, Flags},
    },
    vte::ansi::{Color, NamedColor, Processor},
};
use gpui::{
    Bounds, ClipboardItem, DispatchPhase, Entity, FontStyle, HitboxBehavior, Pixels,
    ScrollWheelEvent, TextStyle, WhiteSpace, canvas, fill, point, size,
};
use language::Buffer;
use settings::Settings as _;
use terminal::terminal_settings::TerminalSettings;
use terminal_view::terminal_element::{BatchedTextRun, LayoutRect, TerminalElement};
use theme_settings::ThemeSettings;
use ui::{IntoElement, prelude::*};

use crate::outputs::{
    OutputContent,
    limits::{COST_OF_OUTPUT, MAX_TEXT_LENGTH, OutputLimits, Refusal, TerminalDrawn},
};
use crate::repl_settings::ReplSettings;

mod printed;
use printed::{Printed, plain_text};
pub(crate) use printed::{ReadText, read_text};

/// The `TerminalOutput` struct handles the parsing and rendering of text input,
/// simulating a basic terminal environment within REPL output.
///
/// `TerminalOutput` is designed to handle various types of text-based output, including:
///
/// * stdout (standard output)
/// * stderr (standard error)
/// * text/plain content
/// * error tracebacks
///
/// It uses the Alacritty terminal emulator backend to process and render text,
/// supporting ANSI escape sequences for text formatting and colors.
///
pub struct TerminalOutput {
    full_buffer: Option<Entity<Buffer>>,
    /// ANSI escape sequence processor for parsing input text. It follows a sequence
    /// from one piece of a stream into the next. Text from a file is read at once,
    /// by a processor of its own, and has none until a kernel adds to it.
    parser: Option<Processor>,
    /// Alacritty terminal instance that manages the terminal state and content.
    /// Text from a file gets as many rows as it fills, and none if it is empty.
    handler: Option<Term<VoidListener>>,
    /// The screen that text from a kernel gets.
    full_size: terminal::TerminalBounds,
    scrollback: usize,
    /// Everything that was printed, where this is an output of a notebook.
    printed: Option<Printed>,
}

/// The longest sequence of colours that text from a file may hold, in characters
/// between `ESC [` and `m`. Foreground and background in 24 bits, with a few
/// attributes before them, take 45.
const MAX_COLOUR_SEQUENCE: usize = 64;

/// Lets through what text saved in a file needs to look as it did: what prints,
/// line feed, carriage return, tab, backspace, and sequences that set colours and
/// attributes or erase part of a line, as progress bars do. Everything else that a
/// terminal would act on is left out before it sees it, each sequence as a whole. A terminal can be told to print a character
/// 65,535 times or to keep megabytes of title, and a file can hold such text
/// without any program having printed it.
///
/// It follows the standard shape of sequences, not the parser of the terminal, and
/// what it lets through is safe whatever that parser makes of what was left out.
#[derive(Default)]
struct SavedTextFilter {
    state: FilterState,
    /// What followed `ESC [` so far.
    parameters: String,
}

#[derive(Clone, Copy, Default)]
enum FilterState {
    #[default]
    Text,
    /// After `ESC`, and after the intermediate characters of a short sequence.
    Escape,
    /// After `ESC [`. `is_plain` as long as only parameters followed.
    Control { is_plain: bool },
    /// Inside a sequence that carries a string, up to the mark that ends it.
    String,
}

impl SavedTextFilter {
    fn keep_sequence(&mut self, last: char, kept: &mut String) {
        kept.push_str("\x1b[");
        kept.push_str(&self.parameters);
        kept.push(last);
        self.state = FilterState::Text;
    }

    /// Adds what is let through of `text` to `kept`. A sequence may begin in one
    /// text and end in the next.
    fn filter(&mut self, text: &str, kept: &mut String) {
        for character in text.chars() {
            match (self.state, character) {
                (_, '\x1b') => self.state = FilterState::Escape,
                (FilterState::Escape, '[') => {
                    self.parameters.clear();
                    self.state = FilterState::Control { is_plain: true };
                }
                (FilterState::Escape, ']' | 'P' | 'X' | '^' | '_') => {
                    self.state = FilterState::String;
                }
                (FilterState::Escape, ' '..='/') => {}
                (FilterState::Escape, '0'..='~') => self.state = FilterState::Text,
                (FilterState::Control { is_plain: true }, 'm') => {
                    self.keep_sequence('m', kept);
                }
                (FilterState::Control { is_plain: true }, 'K')
                    if matches!(self.parameters.as_str(), "" | "0" | "1" | "2") =>
                {
                    self.keep_sequence('K', kept);
                }
                (FilterState::Control { is_plain: true }, '0'..='9' | ';' | ':')
                    if self.parameters.len() < MAX_COLOUR_SEQUENCE =>
                {
                    self.parameters.push(character);
                }
                (FilterState::Control { .. }, '@'..='~') => self.state = FilterState::Text,
                // A terminal skips these inside a sequence and reads on.
                (FilterState::Control { .. }, ' '..='?' | '\u{80}'..) => {
                    self.state = FilterState::Control { is_plain: false };
                }
                (FilterState::String, '\x07' | '\x18' | '\x1a' | '\u{9c}') => {
                    self.state = FilterState::Text;
                }
                (FilterState::String, _) => {}
                // A control character ends a sequence that is not a string, so that
                // one left open does not take the lines after it.
                (_, '\n' | '\r' | '\t' | '\x08') => {
                    self.state = FilterState::Text;
                    kept.push(character);
                }
                (_, '\0'..='\x1f' | '\x7f'..='\u{9f}') => self.state = FilterState::Text,
                (_, _) => {
                    self.state = FilterState::Text;
                    kept.push(character);
                }
            }
        }
    }
}

/// Returns the default text style for the terminal output.
pub fn text_style(window: &mut Window, cx: &App) -> TextStyle {
    let settings = ThemeSettings::get_global(cx).clone();

    let font_size = settings.buffer_font_size(cx).into();
    let font_family = settings.buffer_font.family;
    let font_features = settings.buffer_font.features;
    let font_weight = settings.buffer_font.weight;
    let font_fallbacks = settings.buffer_font.fallbacks;

    let theme = cx.theme();

    TextStyle {
        font_family,
        font_features,
        font_weight,
        font_fallbacks,
        font_size,
        font_style: FontStyle::Normal,
        line_height: window.line_height().into(),
        background_color: Some(theme.colors().terminal_ansi_background),
        white_space: WhiteSpace::Normal,
        // These are going to be overridden per-cell
        color: theme.colors().terminal_foreground,
        ..Default::default()
    }
}

/// Returns the default terminal size for the terminal output.
pub fn terminal_size(window: &mut Window, cx: &mut App) -> terminal::TerminalBounds {
    let text_style = text_style(window, cx);
    let text_system = window.text_system();

    let line_height = window.line_height();

    let font_pixels = text_style.font_size.to_pixels(window.rem_size());
    let font_id = text_system.resolve_font(&text_style.font());

    let cell_width = text_system
        .advance(font_id, font_pixels, 'w')
        .map(|advance| advance.width)
        .unwrap_or(Pixels::ZERO);

    let num_lines = ReplSettings::get_global(cx).max_lines;
    let columns = ReplSettings::get_global(cx).max_columns;

    // Reversed math from terminal::TerminalSize to get pixel width according to terminal width
    let width = columns as f32 * cell_width;
    let height = num_lines as f32 * window.line_height();

    terminal::TerminalBounds {
        cell_width,
        line_height,
        bounds: Bounds {
            origin: gpui::Point::default(),
            size: size(width, height),
        },
    }
}

pub fn max_width_for_columns(
    columns: usize,
    window: &mut Window,
    cx: &App,
) -> Option<gpui::Pixels> {
    if columns == 0 {
        return None;
    }

    let text_style = text_style(window, cx);
    let text_system = window.text_system();
    let font_pixels = text_style.font_size.to_pixels(window.rem_size());
    let font_id = text_system.resolve_font(&text_style.font());
    let cell_width = text_system
        .advance(font_id, font_pixels, 'w')
        .map(|advance| advance.width)
        .unwrap_or(Pixels::ZERO);

    Some(cell_width * columns as f32)
}

impl TerminalOutput {
    /// Creates a new `TerminalOutput` instance.
    ///
    /// This method initializes a new terminal emulator with default configuration
    /// and sets up the necessary components for handling terminal events and rendering.
    ///
    pub(crate) fn new(limits: &OutputLimits, window: &mut Window, cx: &mut App) -> Self {
        let full_size = terminal_size(window, cx);
        Self {
            parser: Some(Processor::new()),
            handler: Some(Self::terminal(limits.scrollback, &full_size)),
            full_size,
            scrollback: limits.scrollback,
            full_buffer: None,
            printed: None,
        }
    }

    fn terminal(scrollback: usize, size: &terminal::TerminalBounds) -> Term<VoidListener> {
        Term::new(
            Config {
                scrolling_history: scrollback,
                ..Config::default()
            },
            size,
            VoidListener,
        )
    }

    /// Creates a new `TerminalOutput` instance with initial content.
    ///
    /// Initializes a new terminal output and populates it with the provided text.
    ///
    /// # Arguments
    ///
    /// * `text` - A string slice containing the initial text for the terminal output.
    /// * `limits` - Says how many lines to keep above those on screen.
    /// * `cx` - A mutable reference to the `WindowContext` for initialization.
    ///
    /// # Returns
    ///
    /// A new instance of `TerminalOutput` containing the provided text.
    pub(crate) fn from(
        text: &str,
        limits: &OutputLimits,
        window: &mut Window,
        cx: &mut App,
    ) -> Self {
        let mut output = Self::new(limits, window, cx);
        output.append_text(text, cx);
        output
    }

    /// Shows text that a kernel sent as it is, and text from a file as `saved`
    /// does.
    pub(crate) fn build(
        text: &str,
        limits: &mut OutputLimits,
        window: &mut Window,
        cx: &mut App,
    ) -> Result<Self, Refusal> {
        if limits.is_from_file() {
            Self::saved(text, limits, window, cx)
        } else {
            Ok(Self::from(text, limits, window, cx))
        }
    }

    /// Shows text that a file holds: what `SavedTextFilter` lets through of it, in
    /// a terminal of as many rows as it fills. Charges `limits` for the terminal.
    fn saved(
        text: &str,
        limits: &mut OutputLimits,
        window: &mut Window,
        cx: &mut App,
    ) -> Result<Self, Refusal> {
        let full_size = terminal_size(window, cx);
        let mut kept = String::with_capacity(text.len());
        SavedTextFilter::default().filter(text, &mut kept);

        let handler = if kept.is_empty() {
            limits.take_drawn(COST_OF_OUTPUT)?;
            None
        } else {
            // The terminal itself says how many rows the text fills. Nothing that is
            // let through moves the cursor up, so it ends on the last of them.
            let mut screen = Self::terminal(limits.scrollback, &full_size);
            Self::advance(&mut Processor::new(), &mut screen, &kept);
            let rows = usize::try_from(screen.grid().cursor.point.line.0)
                .unwrap_or(0)
                .saturating_add(1)
                .min(screen.screen_lines());
            // Asked first: a screen of coloured cells takes as long to measure as
            // to draw, and one that is refused must not have taken that time.
            let (coloured_cells, coloured_runs) = Self::coloured_ground(&screen);
            let ground = limits.take_coloured_ground(coloured_cells, coloured_runs)?;
            let drawn = Self::drawn(&screen, rows, window, cx);
            limits.take_terminal(&drawn, ground, Self::held(rows, screen.columns()))?;
            if rows == screen.screen_lines() {
                Some(screen)
            } else {
                // A grid that is made smaller keeps its memory.
                let filled = terminal::TerminalBounds {
                    bounds: Bounds {
                        origin: full_size.bounds.origin,
                        size: size(
                            full_size.bounds.size.width,
                            rows as f32 * full_size.line_height,
                        ),
                    },
                    ..full_size
                };
                let mut sized = Self::terminal(limits.scrollback, &filled);
                Self::advance(&mut Processor::new(), &mut sized, &kept);
                Some(sized)
            }
        };

        Ok(Self {
            parser: None,
            handler,
            full_size,
            scrollback: limits.scrollback,
            full_buffer: None,
            printed: None,
        })
    }

    /// What a terminal of this size holds, in bytes: two grids, one of which
    /// programs that take over the screen would use.
    fn held(rows: usize, columns: usize) -> usize {
        2usize
            .saturating_mul(rows)
            .saturating_mul(columns)
            .saturating_mul(size_of::<Cell>())
    }

    /// The rectangles and the runs of text that a frame paints for a terminal.
    fn layout(
        handler: &Term<VoidListener>,
        text_style: &TextStyle,
        cx: &App,
    ) -> (Vec<LayoutRect>, Vec<BatchedTextRun>) {
        let grid = handler
            .renderable_content()
            .display_iter
            .map(|ic| terminal::IndexedCell {
                point: ic.point,
                cell: ic.cell.clone(),
            });
        let minimum_contrast = TerminalSettings::get_global(cx).minimum_contrast;
        TerminalElement::layout_grid(grid, 0, text_style, None, minimum_contrast, cx)
    }

    /// The cells of a terminal that have a background of their own, and the runs of
    /// one colour that they come in, as the renderer collects them from each row.
    fn coloured_ground(handler: &Term<VoidListener>) -> (usize, usize) {
        let (mut cells, mut runs) = (0usize, 0usize);
        let mut previous = None;
        for cell in handler.renderable_content().display_iter {
            let ground = if cell.flags.contains(Flags::INVERSE) {
                cell.fg
            } else {
                cell.bg
            };
            if ground == Color::Named(NamedColor::Background) {
                previous = None;
                continue;
            }
            cells += 1;
            let here = (cell.point.line, cell.point.column.0, ground);
            let continues_run = previous.is_some_and(|(line, column, colour)| {
                line == here.0 && column + 1 == here.1 && colour == ground
            });
            if !continues_run {
                runs += 1;
            }
            previous = Some(here);
        }
        (cells, runs)
    }

    /// What a terminal draws in every frame, as a frame lays it out.
    fn drawn(
        handler: &Term<VoidListener>,
        rows: usize,
        window: &mut Window,
        cx: &App,
    ) -> TerminalDrawn {
        let (rectangles, runs) = Self::layout(handler, &text_style(window, cx), cx);
        TerminalDrawn {
            rows,
            runs: runs.len(),
            text_length: runs.iter().map(|run| run.text.len()).sum(),
            rectangles: rectangles.len(),
        }
    }

    /// The rows of the terminal, or `None` for text that needs none.
    #[cfg(test)]
    pub(crate) fn rows(&self) -> Option<usize> {
        self.handler.as_ref().map(|handler| handler.screen_lines())
    }

    /// Keeps `text`, all of what this terminal was made from, to be copied and
    /// scrolled through.
    pub(crate) fn keep(&mut self, text: &str) {
        self.printed = Some(Printed::new(text));
    }

    /// Has the text read by `read` from where it is held as `stored`, if that is
    /// the text of this output.
    pub(crate) fn share_text(&mut self, stored: &str, read: ReadText) {
        if let Some(printed) = &mut self.printed {
            printed.share(stored, read);
        }
    }

    #[cfg(test)]
    pub(crate) fn held_bytes(&self) -> usize {
        self.printed.as_ref().map_or(0, Printed::held_bytes)
    }

    /// Everything the output says, however much of it is on screen.
    pub(crate) fn whole_text(&self, cx: &App) -> String {
        match &self.printed {
            Some(printed) => plain_text(&printed.text(cx)),
            None => self.full_text(),
        }
    }

    /// The printed text, where making it readable would hold up the interface.
    fn large_text(&self, cx: &App) -> Option<String> {
        let text = self.printed.as_ref()?.text(cx);
        (text.len() > MAX_TEXT_LENGTH).then(|| text.into_owned())
    }

    /// Turns the box of `rows` rows. Says whether the wheel was used up.
    fn scroll(&mut self, by: Pixels, rows: usize, cx: &App) -> bool {
        let line_height = self.full_size.line_height;
        let size = terminal::TerminalBounds {
            bounds: Bounds {
                origin: self.full_size.bounds.origin,
                size: size(self.full_size.bounds.size.width, rows as f32 * line_height),
            },
            ..self.full_size
        };
        self.printed
            .as_mut()
            .is_some_and(|printed| printed.scroll(by, &size, cx))
    }

    /// The lines on screen, without the empty ones at the end.
    #[cfg(test)]
    pub(crate) fn visible_lines(&self) -> Vec<String> {
        let scrolled = self.printed.as_ref().and_then(Printed::scrolled);
        let Some(handler) = scrolled.or(self.handler.as_ref()) else {
            return Vec::new();
        };
        let mut lines: Vec<(i32, String)> = Vec::new();
        for cell in handler.renderable_content().display_iter {
            let line = cell.point.line.0;
            if lines.last().is_none_or(|(last, _)| *last != line) {
                lines.push((line, String::new()));
            }
            if let Some((_, text)) = lines.last_mut() {
                text.push(cell.c);
            }
        }
        let mut lines = lines
            .into_iter()
            .map(|(_, text)| text.trim_end().to_string())
            .collect::<Vec<_>>();
        while lines.last().is_some_and(String::is_empty) {
            lines.pop();
        }
        lines
    }

    fn advance(parser: &mut Processor, handler: &mut Term<VoidListener>, text: &str) {
        for byte in text.as_bytes() {
            if *byte == b'\n' {
                // Dirty (?) hack to move the cursor down
                parser.advance(handler, &[b'\r']);
                parser.advance(handler, &[b'\n']);
            } else {
                parser.advance(handler, &[*byte]);
            }
        }
    }

    /// Appends text to the terminal output.
    ///
    /// Processes each byte of the input text, handling newline characters specially
    /// to ensure proper cursor movement. Uses the ANSI parser to process the input
    /// and update the terminal state.
    ///
    /// As an example, if the user runs the following Python code in this REPL:
    ///
    /// ```python
    /// import time
    /// print("Hello,", end="")
    /// time.sleep(1)
    /// print(" world!")
    /// ```
    ///
    /// Then append_text will be called twice, with the following arguments:
    ///
    /// ```ignore
    /// terminal_output.append_text("Hello,");
    /// terminal_output.append_text(" world!");
    /// ```
    /// Resulting in a single output of "Hello, world!".
    ///
    /// # Arguments
    ///
    /// * `text` - A string slice containing the text to be appended.
    pub fn append_text(&mut self, text: &str, _: &mut App) {
        // Text from a file was given the rows it fills, and what is added now comes
        // from a kernel: it gets the whole screen.
        let handler = self
            .handler
            .get_or_insert_with(|| Self::terminal(self.scrollback, &self.full_size));
        if handler.screen_lines() < self.full_size.num_lines() {
            handler.resize(self.full_size);
        }
        let parser = self.parser.get_or_insert_with(Processor::new);
        Self::advance(parser, handler, text);
        if let Some(printed) = &mut self.printed {
            printed.append(text);
        }

        // What was opened holds readable text, to which printed text cannot be
        // added: opening again shows all of it.
        self.full_buffer = None;
    }

    pub fn full_text(&self) -> String {
        let Some(handler) = &self.handler else {
            return String::new();
        };

        fn sanitize(mut line: String) -> Option<String> {
            line.retain(|ch| ch != '\u{0}' && ch != '\r');
            if line.trim().is_empty() {
                return None;
            }
            let trimmed = line.trim_end_matches([' ', '\t']);
            Some(trimmed.to_owned())
        }

        let mut lines = Vec::new();

        // Get the total number of lines, including history
        let total_lines = handler.grid().total_lines();
        let visible_lines = handler.screen_lines();
        let history_lines = total_lines - visible_lines;

        // Capture history lines in correct order (oldest to newest)
        for line in (0..history_lines).rev() {
            let line_index = Line(-(line as i32) - 1);
            let start = Point::new(line_index, Column(0));
            let end = Point::new(line_index, Column(handler.columns() - 1));
            if let Some(cleaned) = sanitize(handler.bounds_to_string(start, end)) {
                lines.push(cleaned);
            }
        }

        // Capture visible lines
        for line in 0..visible_lines {
            let line_index = Line(line as i32);
            let start = Point::new(line_index, Column(0));
            let end = Point::new(line_index, Column(handler.columns() - 1));
            if let Some(cleaned) = sanitize(handler.bounds_to_string(start, end)) {
                lines.push(cleaned);
            }
        }

        if lines.is_empty() {
            String::new()
        } else {
            let mut full_text = lines.join("\n");
            full_text.push('\n');
            full_text
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{TestAppContext, VisualTestContext};
    use settings::SettingsStore;

    fn init_test(cx: &mut TestAppContext) -> &mut VisualTestContext {
        cx.update(|cx| {
            let settings_store = SettingsStore::test(cx);
            cx.set_global(settings_store);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
        });
        cx.add_empty_window()
    }

    /// What a terminal shows of text that a kernel sent in these pieces.
    fn shown(text: &[&str], cx: &mut VisualTestContext) -> String {
        cx.update(|window, cx| {
            let mut output = TerminalOutput::new(&OutputLimits::live(), window, cx);
            for text in text {
                output.append_text(text, cx);
            }
            output.full_text()
        })
    }

    fn saved(text: &str, cx: &mut VisualTestContext) -> TerminalOutput {
        cx.update(|window, cx| {
            TerminalOutput::build(text, &mut OutputLimits::from_file(), window, cx)
                .expect("the text is within the limits")
        })
    }

    fn kept(pieces: &[&str]) -> String {
        let mut filter = SavedTextFilter::default();
        let mut kept = String::new();
        for piece in pieces {
            filter.filter(piece, &mut kept);
        }
        kept
    }

    /// The characters a terminal shows, each with its colours and attributes.
    fn cells(output: &TerminalOutput) -> Vec<String> {
        let Some(handler) = &output.handler else {
            return Vec::new();
        };
        handler
            .renderable_content()
            .display_iter
            .filter(|cell| cell.c != ' ' || cell.bg != Cell::default().bg)
            .map(|cell| {
                format!(
                    "{:?} {} {:?} {:?} {:?}",
                    cell.point, cell.c, cell.fg, cell.bg, cell.flags
                )
            })
            .collect()
    }

    #[test]
    fn test_saved_text_keeps_what_prints_and_its_colours() {
        for text in [
            "plain text, with é and 文字\n",
            "\x1b[31mred\x1b[0m \x1b[1;4;38;5;208morange\x1b[m",
            "\x1b[38;2;255;0;0;48;2;0;0;255mtrue colour\x1b[39;49m",
            "\x1b[38:2::255:0:0mcolons\x1b[0m",
            "a\tb\rc\x08d\n",
            "50%\r\x1b[K\x1b[0K\x1b[1K\x1b[2Kdone",
        ] {
            assert_eq!(kept(&[text]), text);
        }
    }

    #[test]
    fn test_saved_text_loses_every_other_sequence_as_a_whole() {
        let long_title = format!("\x1b]0;{}\x07", "t".repeat(200_000));
        let longest_colours = format!("\x1b[{}m", "1;".repeat(32));
        let too_long_for_colours = format!("\x1b[{}1m", "1;".repeat(32));
        for (text, expected) in [
            // Repeats the character before it, 65,535 times if asked.
            ("a\x1b[3bb", "ab"),
            ("a\x1b[65535bb", "ab"),
            ("a\x1b[65535;1bb", "ab"),
            ("a\x1b[65\x07535bb", "a535bb"),
            ("a\x1b[99999999999999999999999999bb", "ab"),
            ("\x1b[31ma\x1b[65535bb", "\x1b[31mab"),
            // A terminal skips the letter and repeats all the same.
            ("a\x1b[é65535bb", "ab"),
            ("a\x1b[?65535bb", "ab"),
            ("a 65535b", "a 65535b"),
            // Clears the screen, moves the cursor, fills the screen with a letter.
            ("a\x1b[2Jb\x1b[10;10Hc\x1b#8d\x1bce", "abcde"),
            ("a\x1b[?1049hb\x1b[?25lc", "abc"),
            // Erasing is let through for a line only, and in its known forms.
            ("a\x1b[3Kb\x1b[?Kc\x1b[1;2Kd\x1b[ Ke\x1b[2Jf", "abcdef"),
            // Titles, and the stack that keeps copies of them.
            (long_title.as_str(), ""),
            ("\x1b]0;title\x1b\\a\x1b[22tb\x1b[23tc", "abc"),
            ("\x1b]8;;https://example.org\x07link\x1b]8;;\x07", "link"),
            (
                "\x1bPq#0;2;0;0;0\x1b\\a\x1b_application\u{9c}b\x1b^private\x18c",
                "abc",
            ),
            // Colours only as digits, of a bounded length, and nothing between them.
            ("\x1b[31 mx", "x"),
            ("\x1b[<31mx", "x"),
            (longest_colours.as_str(), longest_colours.as_str()),
            (too_long_for_colours.as_str(), ""),
            // Other control characters, as bytes and as characters.
            ("a\x07b\0c\x0cd\x7fe\x0ef", "abcdef"),
            ("a\u{85}b\u{9b}31mc\u{9d}0;title\u{9c}d", "ab31mc0;titled"),
            // A control character ends a sequence, and a line after it is kept.
            ("a\x1b[31\nb", "a\nb"),
            // Unfinished at the end.
            ("a\x1b", "a"),
            ("a\x1b[31", "a"),
            ("a\x1b]0;title", "a"),
            ("a\x1b[31m\x1b(", "a\x1b[31m"),
        ] {
            assert_eq!(kept(&[text]), expected, "{:?}", &text[..text.len().min(40)]);
        }
    }

    #[test]
    fn test_a_sequence_split_between_texts_is_still_one_sequence() {
        for text in [
            "a\x1b[1;31mred\x1b[0m",
            "a\x1b[65535bb",
            "a\x1b[é65535bb",
            "a\x1b]0;title\x07b\x1b]0;title\x1b\\c",
            "a\x1b#8b\x1b(Bc",
            "é\x1b[38;2;255;0;0m文\u{9b}字",
        ] {
            let whole = kept(&[text]);
            for (split, _) in text.char_indices() {
                let (start, end) = text.split_at(split);
                assert_eq!(kept(&[start, end]), whole, "{text:?} split at {split}");
            }
        }
    }

    /// Records what the terminal's own parser asks a terminal to do.
    #[derive(Default)]
    struct Recorder {
        printed: String,
        other: Vec<String>,
    }

    impl alacritty_terminal::vte::Perform for Recorder {
        fn print(&mut self, character: char) {
            self.printed.push(character);
        }

        fn execute(&mut self, byte: u8) {
            if !matches!(byte, b'\n' | b'\r' | b'\t' | 0x08) {
                self.other.push(format!("control character {byte:#x}"));
            }
        }

        fn hook(&mut self, _: &alacritty_terminal::vte::Params, _: &[u8], _: bool, action: char) {
            self.other.push(format!("device control string {action}"));
        }

        fn put(&mut self, byte: u8) {
            self.other.push(format!("byte {byte:#x} of a string"));
        }

        fn osc_dispatch(&mut self, _: &[&[u8]], _: bool) {
            self.other.push("operating system command".to_string());
        }

        fn csi_dispatch(
            &mut self,
            parameters: &alacritty_terminal::vte::Params,
            intermediates: &[u8],
            ignore: bool,
            action: char,
        ) {
            let is_colour = action == 'm' && parameters.len() <= MAX_COLOUR_SEQUENCE;
            let is_line_erase = action == 'K'
                && parameters.len() == 1
                && parameters
                    .iter()
                    .all(|parameter| matches!(parameter, [0..=2]));
            if !(intermediates.is_empty() && !ignore && (is_colour || is_line_erase)) {
                self.other
                    .push(format!("control sequence {intermediates:?} {action}"));
            }
        }

        fn esc_dispatch(&mut self, intermediates: &[u8], _: bool, byte: u8) {
            self.other
                .push(format!("escape sequence {intermediates:?} {byte:#x}"));
        }
    }

    #[test]
    fn test_the_parser_of_the_terminal_is_asked_for_text_colours_and_erasing_only() {
        const ALPHABET: [&str; 25] = [
            "\x1b", "\x1b", "\x1b", "[", "[", "]", "#", "0", "1", "5", "9", ";", ":", "b", "t",
            "J", "K", "m", "é", "\x07", "\u{9b}", "a", "P", "\n", "\\",
        ];
        // A fixed sequence of numbers, so that a failure is the same on every run.
        let mut state: u64 = 0x2545_f491_4f6c_dd1d;
        let mut next = |below: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state % below as u64) as usize
        };

        for _ in 0..4000 {
            let pieces: Vec<String> = (0..1 + next(3))
                .map(|_| {
                    (0..next(40))
                        .map(|_| ALPHABET[next(ALPHABET.len())])
                        .collect()
                })
                .collect();
            let pieces: Vec<&str> = pieces.iter().map(String::as_str).collect();
            let kept = kept(&pieces);

            let mut recorder = Recorder::default();
            let mut parser = alacritty_terminal::vte::Parser::new();
            parser.advance(&mut recorder, kept.as_bytes());
            // Printed only if no sequence was left open.
            parser.advance(&mut recorder, b"Z");

            assert_eq!(
                recorder.other,
                Vec::<String>::new(),
                "{pieces:?} kept as {kept:?}"
            );
            assert!(
                recorder.printed.ends_with('Z'),
                "{pieces:?} kept as {kept:?}"
            );
        }
    }

    #[gpui::test]
    fn test_saved_text_cannot_repeat_characters_or_keep_titles(cx: &mut TestAppContext) {
        let cx = init_test(cx);

        let repeats = "a".to_string() + &"\x1b[é65535b".repeat(2000);
        assert_eq!(saved(&repeats, cx).full_text(), "a\n");

        let titles = format!(
            "\x1b]0;{}\x07{}done",
            "t".repeat(200_000),
            "\x1b[22t".repeat(4096)
        );
        assert_eq!(kept(&[&titles]), "done");
        assert_eq!(saved(&titles, cx).full_text(), "done\n");
    }

    #[gpui::test]
    fn test_saved_text_looks_as_it_does_from_a_kernel(cx: &mut TestAppContext) {
        let cx = init_test(cx);
        let traceback = "\x1b[0;31m---------------------------------------------------------------------------\x1b[0m\n\
            \x1b[0;31mZeroDivisionError\x1b[0m                         Traceback (most recent call last)\n\
            Cell \x1b[0;32mIn[1], line 1\x1b[0m\n\
            \x1b[0;32m----> 1\x1b[0m \x1b[38;5;241m1\x1b[39m\x1b[38;5;241m/\x1b[39m\x1b[38;5;241m0\x1b[39m\n\
            \n\
            \x1b[0;31mZeroDivisionError\x1b[0m: division by zero";
        let progress: String = (0..=10)
            .map(|step| {
                format!(
                    "\r{:3}%|{}{}| {step}/10 [00:0{step}<00:00]",
                    step * 10,
                    "█".repeat(step),
                    " ".repeat(10 - step)
                )
            })
            .collect::<String>()
            + "\n";

        for text in [traceback, progress.as_str()] {
            let from_file = saved(text, cx);
            let from_kernel = cx.update(|window, cx| {
                TerminalOutput::from(text, &OutputLimits::live_in_notebook(), window, cx)
            });
            assert_eq!(kept(&[text]), text);
            assert_eq!(cells(&from_file), cells(&from_kernel));
            assert_eq!(from_file.full_text(), from_kernel.full_text());
            assert!(!cells(&from_file).is_empty());
        }
        assert_eq!(
            saved(&progress, cx).full_text(),
            "100%|██████████| 10/10 [00:010<00:00]\n"
        );
    }

    #[gpui::test]
    fn test_saved_text_gets_the_rows_it_fills(cx: &mut TestAppContext) {
        let cx = init_test(cx);
        let (most_rows, columns) = cx.update(|window, cx| {
            let screen = TerminalOutput::new(&OutputLimits::live(), window, cx);
            let handler = screen.handler.as_ref().expect("a terminal for a kernel");
            (handler.screen_lines(), handler.columns())
        });

        assert_eq!(saved("", cx).rows(), None);
        assert_eq!(saved("\x1b[2J\x07", cx).rows(), None);
        assert_eq!(saved("one line", cx).rows(), Some(1));
        assert_eq!(saved("one\ntwo\nthree", cx).rows(), Some(3));
        // The cursor is on the line after the last.
        assert_eq!(saved("one\n", cx).rows(), Some(2));
        assert_eq!(saved(&"a".repeat(columns), cx).rows(), Some(1));
        assert_eq!(saved(&"a".repeat(2 * columns + 1), cx).rows(), Some(3));

        let many_lines: String = (0..most_rows + 8)
            .map(|line| format!("line {line}\n"))
            .collect();
        let from_file = saved(&many_lines, cx);
        let from_kernel = cx.update(|window, cx| {
            TerminalOutput::from(&many_lines, &OutputLimits::live_in_notebook(), window, cx)
        });
        assert_eq!(from_file.rows(), Some(most_rows));
        assert_eq!(from_file.full_text(), from_kernel.full_text());
        assert!(
            from_file
                .full_text()
                .ends_with(&format!("line {}\n", most_rows + 7))
        );
    }

    #[gpui::test]
    fn test_what_a_kernel_adds_to_saved_text_gets_the_whole_screen(cx: &mut TestAppContext) {
        let cx = init_test(cx);
        let mut output = saved("saved\x1b[3b\n", cx);
        assert_eq!(output.rows(), Some(2));

        let most_rows = cx.update(|window, cx| {
            // Sequences in what a kernel sends are carried out, as they always were.
            output.append_text("live\x1b[2b\n", cx);
            for line in 0..10 {
                output.append_text(&format!("line {line}\n"), cx);
            }
            TerminalOutput::new(&OutputLimits::live(), window, cx).rows()
        });

        assert_eq!(output.rows(), most_rows);
        assert!(
            output.full_text().starts_with("saved\nliveee\nline 0\n"),
            "{}",
            output.full_text()
        );
        assert!(output.full_text().ends_with("line 9\n"));

        let mut empty = saved("", cx);
        cx.update(|_, cx| empty.append_text("text\n", cx));
        assert_eq!(empty.full_text(), "text\n");
        assert_eq!(empty.rows(), most_rows);
    }

    #[gpui::test]
    fn test_text_from_a_kernel_is_shown_as_it_always_was(cx: &mut TestAppContext) {
        let cx = init_test(cx);
        let columns = cx.update(|window, cx| {
            TerminalOutput::new(&OutputLimits::live(), window, cx)
                .handler
                .map_or(0, |handler| handler.columns())
        });

        assert_eq!(shown(&["a\x1b[3bb"], cx), "aaaab\n");
        assert_eq!(shown(&["a\x1b[bb"], cx), "aab\n");
        assert_eq!(shown(&["a\x1b[?65535bb"], cx), "ab\n");
        assert_eq!(shown(&["a 65535b"], cx), "a 65535b\n");
        // No limit of this change is in the way of what a program asks for.
        for sequence in [&["a\x1b[65535bb"][..], &["a\x1b[655", "35bb"]] {
            let text = shown(sequence, cx);
            assert_eq!(text.matches('a').count(), 65_536, "{sequence:?}");
            assert_eq!(text.lines().count(), 65_536usize.div_ceil(columns) + 1);
        }
    }

    #[gpui::test]
    fn test_terminals_are_charged_to_the_notebook(cx: &mut TestAppContext) {
        let cx = init_test(cx);
        let full_screen: String = (0..40).map(|line| format!("line {line}\n")).collect();
        let (built, refusal, after_refusal) = cx.update(|window, cx| {
            let mut limits = OutputLimits::from_file();
            let mut built = 0;
            let refusal = loop {
                limits.start_cell();
                match TerminalOutput::build(&full_screen, &mut limits, window, cx) {
                    Ok(_) => built += 1,
                    Err(refusal) => break refusal,
                }
            };
            limits.start_cell();
            let empty = TerminalOutput::build("", &mut limits, window, cx).map(|_| ());
            (built, refusal, empty)
        });

        // Two grids of 32 rows by 128 columns, 24 bytes a cell.
        assert_eq!(built, 128 * 1024 * 1024 / (2 * 32 * 128 * 24));
        assert_eq!(refusal, Refusal::TooLarge);
        assert_eq!(
            after_refusal,
            Ok(()),
            "text without a terminal takes none of it"
        );
    }

    #[gpui::test]
    fn test_saved_text_is_charged_for_what_its_terminal_paints(cx: &mut TestAppContext) {
        let cx = init_test(cx);
        let screen_of = |line: String| line.repeat(40);
        let mut in_a_cell = |text: String| {
            cx.update(|window, cx| {
                let mut limits = OutputLimits::from_file();
                (0..10_000)
                    .take_while(|_| TerminalOutput::build(&text, &mut limits, window, cx).is_ok())
                    .count()
            })
        };

        let plain = in_a_cell(screen_of("a line of text\n".to_string()));
        let one_line = in_a_cell("a line of text".to_string());
        // A change of colour for every character, and for every eighth.
        let striped = in_a_cell(screen_of(
            "\u{1b}[31mx\u{1b}[32mx".repeat(60) + "\u{1b}[0m\n",
        ));
        let banded = in_a_cell(screen_of(
            "\u{1b}[31mxxxxxxxx\u{1b}[32mxxxxxxxx".repeat(7) + "\u{1b}[0m\n",
        ));
        // Backgrounds, which the renderer compares with each other.
        let filled = in_a_cell(screen_of(format!(
            "\u{1b}[41m{}\u{1b}[0m\n",
            " ".repeat(80)
        )));
        let filled_whole = in_a_cell(screen_of(format!(
            "\u{1b}[41m{}\u{1b}[0m\n",
            " ".repeat(120)
        )));
        let highlighted = in_a_cell(screen_of("a line \u{1b}[7mof\u{1b}[0m text\n".to_string()));
        let blocks = in_a_cell(screen_of("\u{259a}".repeat(120) + "\n"));

        assert_eq!(one_line, 2181);
        assert_eq!(plain, 142);
        assert_eq!((filled, filled_whole), (6, 4));
        // As many colours as cells: the renderer compares each with every other.
        let checkered = |columns: usize| {
            screen_of("\u{1b}[41m \u{1b}[42m ".repeat(columns / 2) + "\u{1b}[0m\n")
        };
        assert_eq!(in_a_cell(checkered(80)), 1);
        assert_eq!(in_a_cell(checkered(120)), 0);
        assert_eq!((striped, banded, highlighted, blocks), (11, 46, 85, 6));
    }

    #[gpui::test]
    fn test_many_small_outputs_hold_what_their_text_needs(cx: &mut TestAppContext) {
        let cx = init_test(cx);
        let full_screen: String = (0..40).map(|line| format!("line {line}\n")).collect();
        let (rows_of_empty, rows_of_one_line, full_screens_after) = cx.update(|window, cx| {
            let mut limits = OutputLimits::from_file();
            let mut build = |text: &str, index: usize| {
                if index.is_multiple_of(500) {
                    limits.start_cell();
                }
                TerminalOutput::build(text, &mut limits, window, cx)
                    .expect("a small output")
                    .rows()
            };
            let rows_of_empty: Vec<_> = (0..2000).map(|index| build("", index)).collect();
            let rows_of_one_line: Vec<_> = (0..2000)
                .map(|index| build("one line of text\n", index))
                .collect();
            let full_screens_after = (0..)
                .take_while(|_| {
                    limits.start_cell();
                    TerminalOutput::build(&full_screen, &mut limits, window, cx).is_ok()
                })
                .count();
            (rows_of_empty, rows_of_one_line, full_screens_after)
        });

        assert_eq!(rows_of_empty, vec![None; 2000]);
        assert_eq!(rows_of_one_line, vec![Some(2); 2000]);
        // Each took two rows of two grids, and the empty ones nothing.
        let held = 2000 * (2 * 2 * 128 * 24);
        assert_eq!(
            full_screens_after,
            (128 * 1024 * 1024 - held) / (2 * 32 * 128 * 24)
        );
    }

    #[gpui::test]
    fn test_max_width_for_columns_zero(cx: &mut TestAppContext) {
        let cx = init_test(cx);
        let result = cx.update(|window, cx| max_width_for_columns(0, window, cx));
        assert!(result.is_none());
    }

    #[gpui::test]
    fn test_max_width_for_columns_matches_cell_width(cx: &mut TestAppContext) {
        let cx = init_test(cx);
        let columns = 5;
        let (result, expected) = cx.update(|window, cx| {
            let text_style = text_style(window, cx);
            let text_system = window.text_system();
            let font_pixels = text_style.font_size.to_pixels(window.rem_size());
            let font_id = text_system.resolve_font(&text_style.font());
            let cell_width = text_system
                .advance(font_id, font_pixels, 'w')
                .map(|advance| advance.width)
                .unwrap_or(gpui::Pixels::ZERO);
            let result = max_width_for_columns(columns, window, cx);
            (result, cell_width * columns as f32)
        });

        let Some(result) = result else {
            panic!("expected max width for columns {columns}");
        };
        let result_f32: f32 = result.into();
        let expected_f32: f32 = expected.into();
        assert!((result_f32 - expected_f32).abs() < 0.01);
    }
    fn kept_output(text: &str, cx: &mut VisualTestContext) -> Entity<TerminalOutput> {
        cx.update(|window, cx| {
            let mut output =
                TerminalOutput::from(text, &OutputLimits::live_in_notebook(), window, cx);
            output.keep(text);
            cx.new(|_| output)
        })
    }

    #[gpui::test]
    fn test_what_was_opened_does_not_take_raw_text_later(cx: &mut TestAppContext) {
        let cx = init_test(cx);
        let output = kept_output("one\n", cx);
        let opened = |cx: &mut VisualTestContext| {
            cx.update(|window, cx| {
                output
                    .update(cx, |output, cx| output.buffer_content(window, cx))
                    .map(|buffer| buffer.read(cx).text())
            })
        };
        assert_eq!(opened(cx).as_deref(), Some("one\n"));

        cx.update(|_, cx| {
            output.update(cx, |output, cx| {
                output.append_text("\x1b[31mred\x1b[0m 10%\r100%\n", cx)
            })
        });

        // "100%" is written over the four characters of "red ".
        assert_eq!(opened(cx).as_deref(), Some("one\n100%10%\n"));
    }

    #[gpui::test]
    fn test_nothing_above_is_found_out_once(cx: &mut TestAppContext) {
        let cx = init_test(cx);
        let output = kept_output("short", cx);
        let wheel_up = |cx: &mut VisualTestContext| {
            cx.update(|_, cx| {
                output.update(cx, |output, cx| {
                    let line = output.full_size.line_height;
                    assert!(!output.scroll(line, 32, cx), "there is nothing above");
                })
            })
        };
        let builds = |cx: &mut VisualTestContext| {
            cx.update(|_, cx| {
                let output = output.read(cx);
                output.printed.as_ref().map_or(0, |printed| printed.builds)
            })
        };

        wheel_up(cx);
        wheel_up(cx);
        assert_eq!(builds(cx), 1);

        // What is added may give the box something to go back to.
        cx.update(|_, cx| output.update(cx, |output, cx| output.append_text(" text", cx)));
        wheel_up(cx);
        assert_eq!(builds(cx), 2);
    }

    #[gpui::test]
    fn test_a_very_large_output_is_copied_in_the_background(cx: &mut TestAppContext) {
        let cx = init_test(cx);
        let text = "\x1b[31ma line\x1b[0m\n".repeat(200_000);
        let output = kept_output(&text, cx);
        let copied = |cx: &mut VisualTestContext| {
            cx.update(|_, cx| cx.read_from_clipboard().and_then(|item| item.text()))
        };

        cx.update(|window, cx| output.copy(window, cx));

        assert!(copied(cx).is_none(), "the click did not wait for the text");
        cx.run_until_parked();
        assert!(copied(cx) == Some("a line\n".repeat(200_000)), "all of it");
    }

    #[gpui::test]
    fn test_a_very_large_output_is_opened_in_the_background(cx: &mut TestAppContext) {
        let cx = init_test(cx);
        let text = "\x1b[31ma line\x1b[0m\n".repeat(200_000);
        let output = kept_output(&text, cx);

        let buffer = cx.update(|window, cx| {
            output
                .update(cx, |output, cx| output.buffer_content(window, cx))
                .expect("it opens")
        });

        let length = |cx: &mut VisualTestContext| cx.update(|_, cx| buffer.read(cx).len());
        assert!(length(cx) == 0, "the click did not wait for the text");
        cx.run_until_parked();
        assert_eq!(length(cx), "a line\n".len() * 200_000);
        cx.update(|_, cx| assert!(!buffer.read(cx).is_dirty(), "nothing to save"));
    }
}

impl Render for TerminalOutput {
    /// Renders the terminal output as a GPUI element.
    ///
    /// Converts the current terminal state into a renderable GPUI element. It handles
    /// the layout of the terminal grid, calculates the dimensions of the output, and
    /// creates a canvas element that paints the terminal cells and background rectangles.
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let text_style = text_style(window, cx);
        let text_system = window.text_system();

        let Some(handler) = &self.handler else {
            // The one line that a terminal without text takes.
            return div()
                .h(text_style.line_height_in_pixels(window.rem_size()))
                .into_any_element();
        };
        let (mut rects, mut batched_text_runs) = Self::layout(handler, &text_style, cx);

        // lines are 0-indexed, so we must add 1 to get the number of lines
        let text_line_height = text_style.line_height_in_pixels(window.rem_size());
        let num_lines = batched_text_runs
            .iter()
            .map(|b| b.start_point.line)
            .max()
            .unwrap_or(0)
            + 1;
        let height = num_lines as f32 * text_line_height;

        // Where the box stands among all the lines, while it is scrolled.
        let mut thumb = None;
        if let Some(scrolled) = self.printed.as_ref().and_then(Printed::scrolled) {
            (rects, batched_text_runs) = Self::layout(scrolled, &text_style, cx);
            let grid = scrolled.grid();
            let total = (grid.history_size() + grid.screen_lines()) as f32;
            let above = (grid.history_size() - grid.display_offset()) as f32;
            thumb = Some((above / total, grid.screen_lines() as f32 / total));
        }
        let thumb_color = cx.theme().colors().scrollbar_thumb_background;
        let scrolls = self.printed.is_some();
        let output = cx.entity();

        let font_pixels = text_style.font_size.to_pixels(window.rem_size());
        let font_id = text_system.resolve_font(&text_style.font());

        let cell_width = text_system
            .advance(font_id, font_pixels, 'w')
            .map(|advance| advance.width)
            .unwrap_or(Pixels::ZERO);

        canvas(
            // prepaint
            move |bounds, window, _| {
                scrolls.then(|| window.insert_hitbox(bounds, HitboxBehavior::Normal))
            },
            // paint
            move |bounds, hitbox, window, cx| {
                for rect in rects {
                    rect.paint(
                        bounds.origin,
                        &terminal::TerminalBounds {
                            cell_width,
                            line_height: text_line_height,
                            bounds,
                        },
                        window,
                    );
                }

                for batch in batched_text_runs {
                    batch.paint(
                        bounds.origin,
                        &terminal::TerminalBounds {
                            cell_width,
                            line_height: text_line_height,
                            bounds,
                        },
                        window,
                        cx,
                    );
                }

                if let Some((top, length)) = thumb {
                    let width = px(4.);
                    let thumb_bounds = Bounds {
                        origin: point(
                            bounds.origin.x + bounds.size.width - width,
                            bounds.origin.y + bounds.size.height * top,
                        ),
                        size: size(width, bounds.size.height * length),
                    };
                    window.paint_quad(fill(thumb_bounds, thumb_color));
                }

                let Some(hitbox) = hitbox else {
                    return;
                };
                let rows = (bounds.size.height / text_line_height).round() as usize;
                // Ahead of the list of cells, which would scroll along with it.
                window.on_mouse_event(move |event: &ScrollWheelEvent, phase, window, cx| {
                    if phase != DispatchPhase::Capture || !hitbox.should_handle_scroll(window) {
                        return;
                    }
                    let by = event.delta.pixel_delta(text_line_height).y;
                    output.update(cx, |output, cx| {
                        if output.scroll(by, rows, cx) {
                            cx.stop_propagation();
                            cx.notify();
                        }
                    });
                });
            },
        )
        // We must set the height explicitly for the editor block to size itself correctly
        .h(height)
        .into_any_element()
    }
}

impl OutputContent for TerminalOutput {
    fn clipboard_content(&self, _window: &Window, cx: &App) -> Option<ClipboardItem> {
        Some(ClipboardItem::new_string(self.whole_text(cx)))
    }

    fn copy(&self, _window: &Window, cx: &mut App) {
        let Some(printed) = self.large_text(cx) else {
            cx.write_to_clipboard(ClipboardItem::new_string(self.whole_text(cx)));
            return;
        };
        let readable = cx.background_spawn(async move { plain_text(&printed) });
        cx.spawn(async move |cx| {
            let readable = readable.await;
            cx.update(|cx| cx.write_to_clipboard(ClipboardItem::new_string(readable)));
        })
        .detach();
    }

    fn has_clipboard_content(&self, _window: &Window, _cx: &App) -> bool {
        true
    }

    fn has_buffer_content(&self, _window: &Window, _cx: &App) -> bool {
        true
    }

    fn buffer_content(&mut self, _: &mut Window, cx: &mut App) -> Option<Entity<Buffer>> {
        if self.full_buffer.as_ref().is_some() {
            return self.full_buffer.clone();
        }

        let large = self.large_text(cx);
        let text = match large {
            Some(_) => String::new(),
            None => self.whole_text(cx),
        };
        let buffer = cx.new(|cx| {
            let mut buffer =
                Buffer::local(text, cx).with_language(language::PLAIN_TEXT.clone(), cx);
            buffer.set_capability(language::Capability::ReadOnly, cx);
            buffer
        });
        if let Some(printed) = large {
            let readable = cx.background_spawn(async move { plain_text(&printed) });
            let buffer = buffer.clone();
            cx.spawn(async move |cx| {
                let readable = readable.await;
                buffer.update(cx, |buffer, cx| buffer.set_text(readable, cx));
            })
            .detach();
        }

        self.full_buffer = Some(buffer.clone());
        Some(buffer)
    }
}
