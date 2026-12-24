//! Draws what is typed in a remote terminal before the remote side echoes it.
//!
//! The engine never touches the terminal: it is told what was typed and what
//! the cursor's row looks like after each update, and answers with the cells
//! to draw over that row.
//!
//! What is typed at a prompt that hides its input must never be drawn, however
//! late or bunched up the output is. Output arrives in the order the keys were
//! handled in but does not say which key it answers, so a line is drawn ahead
//! only once a letter typed on it is seen to come back and no key sent earlier
//! could have been what put it there. Time alone never proves anything and
//! never makes a key forgotten; whatever is in doubt leaves the line undrawn.
//!
//! Two things look on the screen just like an echoing line, for as long as the
//! guesses drawn then wait for their echo: a line that was echoed until the far
//! side stopped doing so without printing anything, and a hidden line at which
//! something else printed the letter that had just been typed.

use std::collections::{BTreeMap, VecDeque, hash_map::DefaultHasher};
use std::hash::{Hash as _, Hasher as _};
use std::ops::Range;
use std::time::{Duration, Instant};

use alacritty_terminal::Term;
use alacritty_terminal::grid::Dimensions as _;
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::TermMode;
use alacritty_terminal::term::cell::{Cell, Flags};
use alacritty_terminal::vte::ansi::{Color, NamedColor};

use crate::IndexedCell;

const MAX_PENDING: usize = 64;
const MAX_UNACCOUNTED_LINES: usize = 16;
const SLOW_SAMPLE: Duration = Duration::from_millis(50);
const SLOW_SMOOTHED: Duration = Duration::from_millis(30);
// A local echo is seen a frame after it arrives, which alone can be 16 ms.
const FAST_SAMPLE: Duration = Duration::from_millis(30);
const FAST_SAMPLES_TO_TURN_OFF: u8 = 4;
const MIN_EXPIRY: Duration = Duration::from_millis(500);
const MAX_EXPIRY: Duration = Duration::from_millis(3000);
const EXPIRY_SLACK: Duration = Duration::from_millis(150);
/// How long a prompt must have been standing still before a line begun at it
/// is followed: one only just printed may be followed at once by the echoes of
/// keys typed before it appeared.
const SETTLED_FOR: Duration = Duration::from_millis(150);

/// Which row of the terminal's history a row is, whatever line of the screen
/// it is on at the moment.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RowIdentity {
    position: usize,
    // With the history full a scroll leaves the position as it was, but moves
    // another row's cells under the cursor.
    cells_address: usize,
    // The rows are reused in turn, so after exactly as many lines as there are
    // rows the same cells are back. What was printed above them is not.
    text_above: u64,
}

/// The row the cursor is on, as the terminal has it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CursorRow {
    pub line: i32,
    pub column: usize,
    pub characters: Vec<char>,
    pub identity: RowIdentity,
}

impl CursorRow {
    /// The cursor's row, when it is one a guess can be made on: the live
    /// screen of a program that is not full-screen, with its cursor showing,
    /// nothing in the row that takes more or less than one cell, and nothing
    /// in it, or about to be written to it, that is there but cannot be seen.
    pub fn of<T>(term: &Term<T>) -> Option<Self> {
        let mode = term.mode();
        if mode.intersects(TermMode::ALT_SCREEN | TermMode::VI)
            || !mode.contains(TermMode::SHOW_CURSOR)
        {
            return None;
        }
        let grid = term.grid();
        if grid.display_offset() != 0 || is_concealed(&grid.cursor.template) {
            return None;
        }
        let point = grid.cursor.point;
        let row = &grid[point.line];
        let mut characters = Vec::with_capacity(grid.columns());
        for column in 0..grid.columns() {
            let cell = &row[Column(column)];
            // A concealed cell is one a program does not want read; a guess
            // beside it would be drawn in plain sight.
            if cell.flags.intersects(
                Flags::WIDE_CHAR
                    | Flags::WIDE_CHAR_SPACER
                    | Flags::LEADING_WIDE_CHAR_SPACER
                    | Flags::HIDDEN,
            ) || cell.zerowidth().is_some_and(|marks| !marks.is_empty())
                || (normalized(cell.c) != ' ' && is_concealed(cell))
            {
                return None;
            }
            // A tab the program printed is kept in the cell it started at.
            characters.push(if cell.c == '\t' { ' ' } else { cell.c });
        }

        let mut text_above = DefaultHasher::new();
        if point.line > grid.topmost_line() {
            for cell in &grid[Line(point.line.0 - 1)][..] {
                cell.c.hash(&mut text_above);
            }
        }
        let identity = RowIdentity {
            position: grid
                .history_size()
                .saturating_add_signed(point.line.0 as isize),
            cells_address: row[..].as_ptr() as usize,
            text_above: text_above.finish(),
        };
        Some(Self {
            line: point.line.0,
            column: point.column.0,
            characters,
            identity,
        })
    }

    /// The text that `later` has more, when it was put in at the cursor.
    fn added_at_the_cursor<'a>(&self, later: &'a Self) -> Option<&'a [char]> {
        let is_same_before =
            later.characters.get(..self.column) == self.characters.get(..self.column);
        later
            .characters
            .get(self.column..later.column)
            .filter(|added| is_same_before && !added.is_empty())
    }
}

fn is_concealed(cell: &Cell) -> bool {
    cell.flags.contains(Flags::HIDDEN) || palette_color(cell.fg) == palette_color(cell.bg)
}

/// The first sixteen colours can be asked for by name or by number.
fn palette_color(color: Color) -> Color {
    match color {
        Color::Named(name) if (name as usize) <= NamedColor::BrightWhite as usize => {
            Color::Indexed(name as u8)
        }
        _ => color,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PredictedCell {
    /// A character that was typed and is not echoed yet.
    Typed(char),
    /// The cell that is at `from_column` in the terminal.
    Moved {
        from_column: usize,
    },
    Blank,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PredictionOverlay {
    pub line: i32,
    pub cells: Vec<(usize, PredictedCell)>,
    pub cursor_column: usize,
}

impl PredictionOverlay {
    /// Draws the guesses into `cells`, which hold the screen a row at a time,
    /// and gives back the character the cursor is on once they are drawn.
    /// `typed` is how a character that is still a guess is told apart.
    /// Nothing is changed, and nothing given back, when the row is not on
    /// screen from its first column.
    pub fn apply(&self, cells: &mut [IndexedCell], typed: Flags) -> Option<char> {
        let start = cells.partition_point(|cell| cell.point.line.0 < self.line);
        let length = cells
            .get(start..)?
            .iter()
            .take_while(|cell| cell.point.line.0 == self.line)
            .count();
        let row = cells.get_mut(start..start + length)?;
        let whole = row
            .iter()
            .enumerate()
            .all(|(column, cell)| cell.point.column.0 == column);
        if row.is_empty() || !whole {
            return None;
        }
        // Read before anything is written: a cell that moved names where it
        // was in the row as the terminal has it.
        let drawn: Vec<(usize, Cell)> = self
            .cells
            .iter()
            .filter_map(|(column, predicted)| {
                let cell = match predicted {
                    PredictedCell::Typed(character) => Cell {
                        c: *character,
                        flags: typed,
                        ..Cell::default()
                    },
                    PredictedCell::Moved { from_column } => row.get(*from_column)?.cell.clone(),
                    PredictedCell::Blank => Cell::default(),
                };
                Some((*column, cell))
            })
            .collect();
        for (column, cell) in drawn {
            if let Some(target) = row.get_mut(column) {
                target.cell = cell;
            }
        }
        row.get(self.cursor_column).map(|cell| cell.cell.c)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Operation {
    Insert(char),
    Backspace,
    Left,
    Right,
}

impl Operation {
    fn from_input(input: &[u8]) -> Option<Self> {
        match input {
            [byte @ 0x20..=0x7e] => Some(Self::Insert(*byte as char)),
            [0x7f] => Some(Self::Backspace),
            b"\x1b[D" | b"\x1bOD" => Some(Self::Left),
            b"\x1b[C" | b"\x1bOC" => Some(Self::Right),
            _ => None,
        }
    }

    /// Punctuation and blanks may be what a prompt masks its input with.
    fn is_letter(self) -> bool {
        matches!(self, Self::Insert(character) if character.is_ascii_alphanumeric())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Source {
    Real(usize),
    Typed,
    Blank,
}

#[derive(Clone, Debug)]
struct RowModel {
    cells: Vec<(char, Source)>,
    cursor: usize,
    /// The columns holding what was typed since the last reset. Only these
    /// are known to be the user's, so only these may be erased or moved over.
    typed: Range<usize>,
}

impl RowModel {
    fn new(row: &CursorRow, typed: Range<usize>) -> Self {
        Self {
            cells: row
                .characters
                .iter()
                .enumerate()
                .map(|(column, character)| (*character, Source::Real(column)))
                .collect(),
            cursor: row.column,
            typed,
        }
    }

    fn apply(&mut self, operation: Operation) -> bool {
        match operation {
            Operation::Insert(character) => {
                // A character in the last column leaves the cursor pending a
                // wrap, and so does what was typed reaching it: neither stays
                // on this row.
                if self.typed.end + 1 >= self.cells.len() {
                    return false;
                }
                // Only what was typed is moved along, into the cell after
                // it. What that cell and the ones after it hold is the
                // shell's: a suggestion it will redraw, or text it will push
                // along, and which of the two cannot be told from here.
                self.cells.remove(self.typed.end);
                self.cells.insert(self.cursor, (character, Source::Typed));
                self.cursor += 1;
                self.typed.end += 1;
            }
            Operation::Backspace => {
                if self.cursor <= self.typed.start {
                    return false;
                }
                // The same the other way: what was typed closes up, and
                // what follows it stays where it is.
                self.cells.insert(self.typed.end, (' ', Source::Blank));
                self.cells.remove(self.cursor - 1);
                self.cursor -= 1;
                self.typed.end -= 1;
            }
            Operation::Left => {
                if self.cursor <= self.typed.start {
                    return false;
                }
                self.cursor -= 1;
            }
            Operation::Right => {
                if self.cursor >= self.typed.end {
                    return false;
                }
                self.cursor += 1;
            }
        }
        true
    }

    /// What precedes the typed text counts too: with another prompt there, this
    /// is not the row the text was typed in, however little of it is left.
    fn matches(&self, row: &CursorRow) -> bool {
        self.cursor == row.column
            && (0..self.typed.end).all(|column| {
                match (self.cells.get(column), row.characters.get(column)) {
                    (Some((guessed, _)), Some(shown)) => normalized(*guessed) == normalized(*shown),
                    _ => false,
                }
            })
    }
}

fn normalized(character: char) -> char {
    match character {
        '\t' | '\0' => ' ',
        _ => character,
    }
}

struct Pending {
    operation: Operation,
    sent_at: Instant,
}

/// Decides, in automatic mode, whether the echo is slow enough to be worth
/// guessing.
#[derive(Default)]
struct RoundTripGate {
    smoothed: Option<Duration>,
    slow: bool,
    fast_samples: u8,
}

impl RoundTripGate {
    fn sample(&mut self, sample: Duration) {
        let smoothed = match self.smoothed {
            Some(smoothed) => (smoothed * 7 + sample) / 8,
            None => sample,
        };
        self.smoothed = Some(smoothed);
        if sample < FAST_SAMPLE {
            self.fast_samples = self.fast_samples.saturating_add(1);
            if self.fast_samples >= FAST_SAMPLES_TO_TURN_OFF {
                self.slow = false;
                // Without this an old slow average would turn it back on at
                // the next sample, however fast.
                self.smoothed = Some(sample);
                return;
            }
        } else {
            self.fast_samples = 0;
        }
        if sample >= SLOW_SAMPLE || smoothed >= SLOW_SMOOTHED {
            self.slow = true;
        }
    }
}

/// How many times each character occurs in a text, blanks left out.
#[derive(Clone, Default)]
struct Characters(BTreeMap<char, usize>);

impl Characters {
    fn of(characters: impl IntoIterator<Item = char>) -> Self {
        let mut counted = Self::default();
        for character in characters {
            counted.add(character);
        }
        counted
    }

    fn add(&mut self, character: char) {
        if !normalized(character).is_whitespace() {
            let count = self.0.entry(character).or_default();
            *count = count.saturating_add(1);
        }
    }

    fn contains(&self, other: &Self) -> bool {
        other
            .0
            .iter()
            .all(|(character, count)| self.0.get(character).is_some_and(|own| own >= count))
    }

    /// Makes this contain everything `other` contains.
    fn cover(&mut self, other: &Self) {
        for (character, count) in &other.0 {
            let own = self.0.entry(*character).or_default();
            *own = (*own).max(*count);
        }
    }
}

/// What was sent on earlier lines and may, for all that has been seen, still
/// be on its way back.
struct Unaccounted {
    /// What was typed on each such line. An echo of one of them can put on a
    /// later row only what is made of the same characters.
    lines: VecDeque<Characters>,
    /// Something was sent whose answer cannot be foretold: a completion, a
    /// line out of the history.
    unknown: bool,
    /// The row such a key was sent on, when nothing else was on its way: text
    /// that is put in at the cursor there is then the answer.
    unknown_sent_on: Option<CursorRow>,
}

impl Unaccounted {
    fn nothing(&self) -> bool {
        self.lines.is_empty() && !self.unknown
    }

    fn add_line(&mut self, characters: Characters) {
        if characters.0.is_empty() {
            return;
        }
        if self.lines.len() >= MAX_UNACCOUNTED_LINES
            && let Some(latest) = self.lines.back_mut()
        {
            latest.cover(&characters);
            return;
        }
        self.lines.push_back(characters);
    }

    fn may_show(&self, characters: &Characters) -> bool {
        self.lines.iter().any(|line| line.contains(characters))
    }

    fn clear(&mut self) {
        self.lines.clear();
        self.unknown = false;
        self.unknown_sent_on = None;
    }
}

/// What was typed at a prompt, followed key by key on the prompt's row.
struct FollowedText {
    /// The row as the terminal last had it, when it agreed with what was typed.
    confirmed: RowModel,
    /// `confirmed` with every unanswered key applied.
    predicted: RowModel,
    /// The keys not answered yet, oldest first.
    pending: VecDeque<Pending>,
    /// Something typed here was echoed, and nothing sent on an earlier line
    /// can have been what was seen.
    proven: bool,
}

/// The keys a look at the row showed to be answered.
struct Answered {
    keys: usize,
    last_sent_at: Instant,
    /// Only letters and digits, each now in a cell that did not hold it.
    letters_appeared: bool,
    has_letters: bool,
}

impl FollowedText {
    fn new(row: &CursorRow) -> Self {
        let confirmed = RowModel::new(row, row.column..row.column);
        Self {
            predicted: confirmed.clone(),
            confirmed,
            pending: VecDeque::new(),
            proven: false,
        }
    }

    fn send(&mut self, operation: Operation, now: Instant) -> bool {
        if self.pending.len() >= MAX_PENDING || !self.predicted.apply(operation) {
            return false;
        }
        self.pending.push_back(Pending {
            operation,
            sent_at: now,
        });
        true
    }

    /// Takes the keys that `row` answers off the list, or gives an error when
    /// what was typed does not explain the row.
    fn look(&mut self, row: &CursorRow) -> Result<Option<Answered>, Unexplained> {
        if row.characters.len() != self.confirmed.cells.len() {
            return Err(Unexplained);
        }
        let mut model = self.confirmed.clone();
        let mut answered = None;
        if !model.matches(row) {
            // The fewest keys that explain the row. Keys that cancel out would
            // let more of them fit, and the echoes of those may be yet to come.
            for (index, pending) in self.pending.iter().enumerate() {
                if !model.apply(pending.operation) {
                    return Err(Unexplained);
                }
                if model.matches(row) {
                    answered = Some(Answered {
                        keys: index + 1,
                        last_sent_at: pending.sent_at,
                        letters_appeared: self.letters_appeared(index + 1, model.cursor),
                        has_letters: self
                            .pending
                            .iter()
                            .take(index + 1)
                            .any(|pending| pending.operation.is_letter()),
                    });
                    break;
                }
            }
            if answered.is_none() {
                return Err(Unexplained);
            }
        }

        if let Some(answered) = &answered {
            self.pending.drain(..answered.keys);
        }
        self.confirmed = RowModel::new(row, model.typed);
        self.predicted = self.confirmed.clone();
        for pending in &self.pending {
            if !self.predicted.apply(pending.operation) {
                return Err(Unexplained);
            }
        }
        if self.confirmed.typed.is_empty() {
            self.proven = false;
        }
        Ok(answered)
    }

    /// Whether the first `keys` unanswered keys are letters and digits only,
    /// the last of them now left of `cursor`, and none was in its cell already:
    /// a cursor that only steps over a letter echoes nothing.
    fn letters_appeared(&self, keys: usize, cursor: usize) -> bool {
        let Some(first_column) = cursor.checked_sub(keys) else {
            return false;
        };
        self.pending
            .iter()
            .take(keys)
            .enumerate()
            .all(|(index, pending)| {
                let cell = self.confirmed.cells.get(first_column + index);
                pending.operation.is_letter()
                    && cell.is_some_and(|(shown, _)| Operation::Insert(*shown) != pending.operation)
            })
    }

    /// The rest may be what a prompt masks its input with.
    fn typed_letters(&self) -> Characters {
        Characters::of(
            self.confirmed
                .cells
                .iter()
                .take(self.confirmed.typed.end)
                .skip(self.confirmed.typed.start)
                .map(|(character, _)| *character)
                .filter(char::is_ascii_alphanumeric),
        )
    }
}

struct Unexplained;

/// Everything typed between two Enters.
#[derive(Default)]
struct TypedLine {
    /// All that was typed on it, answered or not: a shell that draws its line
    /// again for one key prints the rest too.
    characters: Characters,
    /// Nothing more is drawn or followed on this line.
    locked: bool,
    /// Keys were sent on it that nothing will be seen to answer.
    unaccounted: bool,
    followed: Option<FollowedText>,
}

impl TypedLine {
    fn has_unanswered_keys(&self) -> bool {
        self.unaccounted
            || self
                .followed
                .as_ref()
                .is_some_and(|followed| !followed.pending.is_empty())
    }

    fn lock(&mut self) {
        self.unaccounted = self.has_unanswered_keys();
        self.followed = None;
        self.locked = true;
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum UnansweredEnters {
    None,
    One,
    /// Which of them a line break answers cannot be told.
    Several,
}

pub struct PredictiveEcho {
    always: bool,
    gate: RoundTripGate,
    /// The row at the last look, `None` when there was none to guess on.
    row: Option<CursorRow>,
    row_changed_at: Option<Instant>,
    /// Outlives looks at which there was no row.
    identity: Option<RowIdentity>,
    /// The line being typed.
    line: TypedLine,
    /// The line whose Enter is the one unanswered.
    ended_line: Option<TypedLine>,
    enters: UnansweredEnters,
    last_key_at: Option<Instant>,
    identity_changed_since_last_key: bool,
    unaccounted: Unaccounted,
}

impl PredictiveEcho {
    /// `always` draws guesses whatever the round trip; otherwise only while
    /// the echo is measured to be slow.
    ///
    /// Keys may have been sent before there was an engine to see them, so it
    /// starts in the middle of a line it knows nothing about.
    pub fn new(always: bool) -> Self {
        Self {
            always,
            gate: RoundTripGate::default(),
            row: None,
            row_changed_at: None,
            identity: None,
            line: TypedLine {
                locked: true,
                ..TypedLine::default()
            },
            ended_line: None,
            enters: UnansweredEnters::None,
            last_key_at: None,
            identity_changed_since_last_key: false,
            unaccounted: Unaccounted {
                lines: VecDeque::new(),
                unknown: true,
                unknown_sent_on: None,
            },
        }
    }

    pub fn set_always(&mut self, always: bool) {
        self.always = always;
    }

    /// Call with what is about to be sent. `row` is `None` while the terminal
    /// is in a state nothing can be guessed in.
    pub fn on_input(&mut self, input: &[u8], row: Option<&CursorRow>, now: Instant) {
        self.on_output(row, now);
        if input == b"\r" {
            self.end_line();
        } else if let Some(operation) = Operation::from_input(input) {
            self.send_key(operation, now);
        } else {
            self.send_unknown(input, now);
        }
        self.last_key_at = Some(now);
        self.identity_changed_since_last_key = false;
    }

    fn end_line(&mut self) {
        let line = std::mem::take(&mut self.line);
        if self.enters == UnansweredEnters::None {
            self.enters = UnansweredEnters::One;
            self.ended_line = Some(line);
        } else {
            self.enters = UnansweredEnters::Several;
            if let Some(ended_line) = self.ended_line.take() {
                self.settle(ended_line);
            }
            self.settle(line);
        }
        // From here on the row also changes because of Enter.
        self.unaccounted.unknown_sent_on = None;
    }

    fn send_key(&mut self, operation: Operation, now: Instant) {
        if !self.follow_key(operation, now) {
            self.line.lock();
            self.line.unaccounted = true;
        }
        // The terminal itself echoes a cursor key as what it consists of.
        let echo = match operation {
            Operation::Insert(character) => &[character][..],
            Operation::Left => &['^', '[', '[', 'O', 'D'],
            Operation::Right => &['^', '[', '[', 'O', 'C'],
            Operation::Backspace => &[],
        };
        for character in echo {
            self.line.characters.add(*character);
        }
    }

    fn follow_key(&mut self, operation: Operation, now: Instant) -> bool {
        if self.line.locked || self.enters != UnansweredEnters::None {
            return false;
        }
        let Some(row) = self
            .row
            .as_ref()
            .filter(|row| row.column < row.characters.len())
        else {
            return false;
        };
        if self.line.followed.is_none() && !self.can_begin_line(now) {
            return false;
        }
        self.line
            .followed
            .get_or_insert_with(|| FollowedText::new(row))
            .send(operation, now)
    }

    /// Whether a line may begin on the row: something must stand left of the
    /// cursor, and not only what was typed before the row was there.
    ///
    /// On an empty row nobody has asked for anything yet. The terminal itself
    /// echoes there while a command is starting, up to the moment the command
    /// hides what is typed, and the first letters of a prompt look like echoes.
    fn can_begin_line(&self, now: Instant) -> bool {
        let is_settled = self
            .row_changed_at
            .is_some_and(|changed_at| now.saturating_duration_since(changed_at) >= SETTLED_FOR);
        let Some(row) = self.row.as_ref().filter(|_| is_settled) else {
            return false;
        };
        let before_cursor = Characters::of(row.characters.iter().copied().take(row.column));
        !before_cursor.0.is_empty()
            && !self.line.characters.contains(&before_cursor)
            && !self.unaccounted.may_show(&before_cursor)
    }

    fn send_unknown(&mut self, input: &[u8], now: Instant) {
        // What a program is still printing could be taken for the answer, but
        // not on a row that so far shows only the prompt and what was typed.
        let row_is_accounted_for = self.line.followed.is_some() || self.can_begin_line(now);
        let nothing_on_its_way = row_is_accounted_for
            && self.unaccounted.nothing()
            && self.enters == UnansweredEnters::None
            && !self.line.has_unanswered_keys();
        self.unaccounted.unknown_sent_on = if nothing_on_its_way {
            self.row.clone()
        } else {
            None
        };
        self.unaccounted.unknown = true;
        self.line.lock();
        // The line before can no longer tell that everything is answered.
        if let Some(ended_line) = &mut self.ended_line {
            ended_line.lock();
        }

        // Pasted text comes back like typed text does, a piece at a time.
        let text = input.strip_prefix(b"\x1b[200~").unwrap_or(input);
        if !text.starts_with(b"\x1b") {
            for byte in text.iter().filter(|byte| byte.is_ascii_graphic()) {
                self.line.characters.add(char::from(*byte));
                self.line.unaccounted = true;
            }
        }
    }

    /// Call after the terminal changed, with the cursor's row as it is now.
    pub fn on_output(&mut self, row: Option<&CursorRow>, now: Instant) {
        let resized_while_typing =
            self.line.followed.is_some()
                && self.row.as_ref().zip(row).is_some_and(|(before, after)| {
                    before.characters.len() != after.characters.len()
                });
        if self.row.as_ref() != row || self.row_changed_at.is_none() {
            self.row_changed_at = Some(now);
            self.row = row.cloned();
        }
        let Some(row) = row else {
            if self.line.followed.is_some() {
                self.line.lock();
            }
            return;
        };

        if let Some(sent_on) = &self.unaccounted.unknown_sent_on {
            // Any program can print a line, or draw the prompt again.
            if sent_on.identity != row.identity {
                self.unaccounted.unknown_sent_on = None;
            } else if let Some(added) = sent_on.added_at_the_cursor(row) {
                // A shell that draws the line again prints this too.
                for character in added {
                    self.line.characters.add(*character);
                }
                self.unaccounted.unknown = false;
                self.unaccounted.unknown_sent_on = None;
            }
        }
        if self
            .identity
            .replace(row.identity)
            .is_some_and(|identity| identity != row.identity)
        {
            self.identity_changed_since_last_key = true;
            self.leave_row();
        }
        if resized_while_typing {
            self.line.lock();
        }
        // The echoes that may still come stay accounted for: a pause does not
        // mean they are not on their way.
        if self.enters == UnansweredEnters::Several
            && self.identity_changed_since_last_key
            && self
                .last_key_at
                .is_none_or(|sent_at| now.saturating_duration_since(sent_at) >= MAX_EXPIRY)
        {
            self.enters = UnansweredEnters::None;
        }

        if let Some(ended_line) = &mut self.ended_line {
            Self::look(ended_line, &mut self.unaccounted, row);
        }
        self.look_at_line(row, now);
    }

    fn leave_row(&mut self) {
        match self.enters {
            UnansweredEnters::None => {
                let line = std::mem::take(&mut self.line);
                // The far side may still be on the same line, so what was
                // typed on it so far stays part of it.
                self.line.characters = line.characters.clone();
                self.settle(line);
            }
            UnansweredEnters::One => {
                self.enters = UnansweredEnters::None;
                let Some(line) = self.ended_line.take() else {
                    return;
                };
                let seen_in_full = !line.has_unanswered_keys()
                    && line.followed.as_ref().is_some_and(|text| text.proven);
                self.settle(line);
                // A whole line came back as it was typed, and then its Enter
                // did: this is as sure as it gets that a key whose answer
                // cannot be foretold has been answered.
                if seen_in_full {
                    self.unaccounted.clear();
                }
            }
            UnansweredEnters::Several => {}
        }
    }

    /// Keeps in mind what may still come back of a line that is over.
    fn settle(&mut self, line: TypedLine) {
        if line.has_unanswered_keys() {
            self.unaccounted.add_line(line.characters);
        }
    }

    fn look_at_line(&mut self, row: &CursorRow, now: Instant) {
        // Set once the oldest guess has run out of time: the terminal's timer
        // asked for this look, or the terminal was not on screen until now.
        let overdue = self.is_overdue(now);
        let answered = Self::look(&mut self.line, &mut self.unaccounted, row);
        // How long an echo took is not known when it was found this late, nor
        // when it may be another key's.
        if let Some(answered) = answered
            && answered.keys == 1
            && answered.letters_appeared
            && !overdue
            && self.is_drawable()
        {
            self.gate
                .sample(now.saturating_duration_since(answered.last_sent_at));
        }
        if self.is_overdue(now) {
            self.line.lock();
        }
    }

    fn look(
        line: &mut TypedLine,
        unaccounted: &mut Unaccounted,
        row: &CursorRow,
    ) -> Option<Answered> {
        let followed = line.followed.as_mut()?;
        let Ok(answered) = followed.look(row) else {
            line.lock();
            return None;
        };
        if let Some(answered) = &answered
            && answered.letters_appeared
            && !unaccounted.may_show(&followed.typed_letters())
        {
            followed.proven = true;
            // A later key was answered, so every earlier one has been. That is
            // not certain while anything at all could have been on its way.
            if !unaccounted.unknown {
                unaccounted.clear();
                line.unaccounted = false;
            }
        }
        // The row may have come to look like this without them.
        if let Some(answered) = &answered
            && answered.has_letters
            && !answered.letters_appeared
            && !followed.proven
        {
            line.unaccounted = true;
        }
        answered
    }

    fn is_drawable(&self) -> bool {
        !self.unaccounted.unknown
            && self
                .line
                .followed
                .as_ref()
                .is_some_and(|followed| followed.proven)
    }

    fn is_overdue(&self, now: Instant) -> bool {
        self.next_deadline().is_some_and(|deadline| now >= deadline)
    }

    /// How long a guess waits for its echo.
    fn expiry(&self) -> Duration {
        match self.gate.smoothed {
            Some(smoothed) => (smoothed.mul_f32(2.5) + EXPIRY_SLACK).clamp(MIN_EXPIRY, MAX_EXPIRY),
            None => MAX_EXPIRY,
        }
    }

    /// When the oldest guess is given up on, if nothing confirms it first.
    pub fn next_deadline(&self) -> Option<Instant> {
        let oldest = self.line.followed.as_ref()?.pending.front()?;
        Some(oldest.sent_at + self.expiry())
    }

    #[cfg(test)]
    pub fn has_pending(&self) -> bool {
        self.line
            .followed
            .as_ref()
            .is_some_and(|followed| !followed.pending.is_empty())
    }

    pub fn overlay(&self) -> Option<PredictionOverlay> {
        if !self.is_drawable() || !(self.always || self.gate.slow) {
            return None;
        }
        let followed = self.line.followed.as_ref()?;
        if followed.pending.is_empty() {
            return None;
        }
        let cells = followed
            .predicted
            .cells
            .iter()
            .enumerate()
            .filter_map(|(column, (character, source))| match source {
                Source::Real(from_column) if *from_column == column => None,
                Source::Real(from_column) => Some((
                    column,
                    PredictedCell::Moved {
                        from_column: *from_column,
                    },
                )),
                Source::Typed => Some((column, PredictedCell::Typed(*character))),
                Source::Blank => Some((column, PredictedCell::Blank)),
            })
            .collect();
        Some(PredictionOverlay {
            line: self.row.as_ref()?.line,
            cells,
            cursor_column: followed.predicted.cursor,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WIDTH: usize = 20;

    fn row(text: &str, column: usize) -> CursorRow {
        row_on_line(0, text, column)
    }

    fn row_on_line(line: i32, text: &str, column: usize) -> CursorRow {
        let mut characters: Vec<char> = text.chars().collect();
        assert!(characters.len() <= WIDTH);
        characters.resize(WIDTH, ' ');
        CursorRow {
            line,
            column,
            characters,
            identity: RowIdentity {
                position: (line + 10) as usize,
                ..RowIdentity::default()
            },
        }
    }

    fn typed_cells(overlay: &PredictionOverlay) -> String {
        overlay
            .cells
            .iter()
            .filter_map(|(_, cell)| match cell {
                PredictedCell::Typed(character) => Some(*character),
                _ => None,
            })
            .collect()
    }

    /// An engine that saw everything sent so far come back, at a prompt that
    /// has been waiting on screen for long enough, and the time it is then.
    fn engine_at(prompt: &CursorRow, always: bool) -> (PredictiveEcho, Instant) {
        let start = Instant::now();
        let mut engine = PredictiveEcho::new(always);
        engine.on_input(b"\r", Some(&row_on_line(-2, "$ ", 2)), start);
        engine.on_output(Some(&row_on_line(-1, "$ ", 2)), start);
        let settled = start + SETTLED_FOR;
        engine.on_input(b"a", Some(&row_on_line(-1, "$ ", 2)), settled);
        engine.on_output(Some(&row_on_line(-1, "$ a", 3)), settled);
        engine.on_input(b"\r", Some(&row_on_line(-1, "$ a", 3)), settled);
        engine.on_output(Some(prompt), settled);
        engine.gate = RoundTripGate::default();
        (engine, settled + SETTLED_FOR)
    }

    /// An engine at a `$ ` prompt whose first typed character, `l`, was
    /// echoed, so that guesses are drawn from here on.
    fn engine_after_first_echo() -> (PredictiveEcho, Instant) {
        let (mut engine, now) = engine_at(&row("$ ", 2), true);
        engine.on_input(b"l", Some(&row("$ ", 2)), now);
        engine.on_output(Some(&row("$ l", 3)), now);
        assert!(engine.overlay().is_none());
        (engine, now)
    }

    #[test]
    fn nothing_is_drawn_until_the_remote_side_echoes_something_typed() {
        let prompt = row("Password: ", 10);
        let (mut engine, now) = engine_at(&prompt, true);

        for byte in b"hunter2" {
            engine.on_input(&[*byte], Some(&prompt), now);
            assert_eq!(engine.overlay(), None);
        }
        assert!(engine.has_pending());
    }

    #[test]
    fn a_masked_echo_is_a_wrong_guess_and_never_unlocks_drawing() {
        let (mut engine, now) = engine_at(&row("Password: ", 10), true);
        engine.on_input(b"h", Some(&row("Password: ", 10)), now);
        engine.on_output(Some(&row("Password: *", 11)), now);
        assert!(!engine.has_pending());

        // Typing the mask character itself matches its echo, yet must not
        // count as proof that input is shown.
        engine.on_input(b"*", Some(&row("Password: *", 11)), now);
        engine.on_output(Some(&row("Password: **", 12)), now);
        engine.on_input(b"x", Some(&row("Password: **", 12)), now);
        assert_eq!(engine.overlay(), None);
    }

    #[test]
    fn only_the_echo_of_a_letter_or_a_digit_unlocks_drawing() {
        // Any of the rest may be what a prompt masks its input with.
        for (character, unlocks) in [
            (' ', false),
            ('#', false),
            ('*', false),
            ('.', false),
            ('-', false),
            ('_', false),
            ('a', true),
            ('Z', true),
            ('7', true),
        ] {
            let (mut engine, now) = engine_at(&row("$ ", 2), true);
            let mut text = String::from("$ ");
            engine.on_input(&[character as u8], Some(&row(&text, 2)), now);
            text.push(character);
            engine.on_output(Some(&row(&text, 3)), now);
            engine.on_input(b"x", Some(&row(&text, 3)), now);
            assert_eq!(engine.overlay().is_some(), unlocks, "{character:?}");
        }
    }

    #[test]
    fn typing_after_the_first_echo_is_drawn_at_once() {
        let (mut engine, now) = engine_after_first_echo();

        engine.on_input(b"s", Some(&row("$ l", 3)), now);
        assert_eq!(
            engine.overlay(),
            Some(PredictionOverlay {
                line: 0,
                cells: vec![(3, PredictedCell::Typed('s'))],
                cursor_column: 4,
            })
        );
    }

    #[test]
    fn echoes_confirm_guesses_in_order_and_keep_the_rest() {
        let (mut engine, now) = engine_after_first_echo();
        for byte in b"s -a" {
            engine.on_input(&[*byte], Some(&row("$ l", 3)), now);
        }
        assert_eq!(typed_cells(&engine.overlay().expect("drawn")), "s -a");

        engine.on_output(Some(&row("$ ls ", 5)), now);
        let overlay = engine.overlay().expect("still drawn");
        assert_eq!(typed_cells(&overlay), "-a");
        assert_eq!(overlay.cells[0].0, 5);
        assert_eq!(overlay.cursor_column, 7);

        engine.on_output(Some(&row("$ ls -a", 7)), now);
        assert_eq!(engine.overlay(), None);
        assert!(!engine.has_pending());
    }

    #[test]
    fn an_unchanged_row_keeps_the_guesses_waiting() {
        let (mut engine, now) = engine_after_first_echo();
        engine.on_input(b"s", Some(&row("$ l", 3)), now);

        let measured = engine.gate.smoothed;
        engine.on_output(Some(&row("$ l", 3)), now + Duration::from_millis(400));
        assert_eq!(typed_cells(&engine.overlay().expect("drawn")), "s");
        // Nothing was echoed, so nothing was learnt about how long an echo
        // takes.
        assert_eq!(engine.gate.smoothed, measured);
    }

    #[test]
    fn a_different_character_clears_everything_and_locks_drawing_again() {
        let (mut engine, now) = engine_after_first_echo();
        engine.on_input(b"s", Some(&row("$ l", 3)), now);
        engine.on_input(b"x", Some(&row("$ l", 3)), now);

        engine.on_output(Some(&row("$ lS", 4)), now);
        assert_eq!(engine.overlay(), None);
        assert!(!engine.has_pending());

        engine.on_input(b"y", Some(&row("$ lS", 4)), now);
        assert_eq!(engine.overlay(), None);
    }

    #[test]
    fn the_cursor_leaving_the_row_clears_everything() {
        let (mut engine, now) = engine_after_first_echo();
        engine.on_input(b"s", Some(&row("$ l", 3)), now);

        engine.on_output(Some(&row_on_line(1, "$ ", 2)), now);
        assert!(!engine.has_pending());
    }

    #[test]
    fn output_nobody_typed_for_locks_drawing_again() {
        let (mut engine, now) = engine_after_first_echo();

        // Nothing is pending, and the program prints a prompt on the same row.
        engine.on_output(Some(&row("$ l Password: ", 14)), now);
        engine.on_input(b"h", Some(&row("$ l Password: ", 14)), now);
        assert_eq!(engine.overlay(), None);
    }

    #[test]
    fn a_row_that_became_another_prompt_locks_drawing_again() {
        let (mut engine, now) = engine_at(&row("ab: ", 4), true);
        engine.on_input(b"x", Some(&row("ab: ", 4)), now);
        engine.on_output(Some(&row("ab: x", 5)), now);
        engine.on_input(b"\x7f", Some(&row("ab: x", 5)), now);
        engine.on_output(Some(&row("ab: ", 4)), now);

        // Nothing typed is left to compare, and the cursor is where it was.
        engine.on_output(Some(&row("PW: ", 4)), now);
        engine.on_input(b"h", Some(&row("PW: ", 4)), now);
        assert_eq!(engine.overlay(), None);
    }

    #[test]
    fn input_that_cannot_be_guessed_clears_everything() {
        let inputs: [&[u8]; 8] = [
            b"\r",
            b"\t",
            b"\x1b[A",
            b"\x03",
            b"ab",
            "é".as_bytes(),
            b"\x1b[200~pasted\x1b[201~",
            b"\x08",
        ];
        for input in inputs {
            let (mut engine, now) = engine_after_first_echo();
            engine.on_input(b"s", Some(&row("$ l", 3)), now);
            engine.on_input(input, Some(&row("$ l", 3)), now);
            assert!(!engine.has_pending(), "{input:?}");
            engine.on_input(b"x", Some(&row("$ l", 3)), now);
            assert_eq!(engine.overlay(), None, "{input:?}");
        }
    }

    #[test]
    fn a_terminal_state_nothing_can_be_guessed_in_clears_everything() {
        let (mut engine, now) = engine_after_first_echo();
        engine.on_input(b"s", Some(&row("$ l", 3)), now);

        engine.on_output(None, now);
        assert!(!engine.has_pending());

        engine.on_input(b"x", None, now);
        assert!(!engine.has_pending());
    }

    #[test]
    fn backspace_erases_only_what_was_typed_since_the_last_reset() {
        let (mut engine, now) = engine_after_first_echo();
        engine.on_input(b"s", Some(&row("$ l", 3)), now);
        engine.on_input(b"\x7f", Some(&row("$ l", 3)), now);
        // The `s` was typed and erased before any echo: the row is as it was.
        let overlay = engine.overlay().expect("drawn");
        assert_eq!(typed_cells(&overlay), "");
        assert_eq!(overlay.cursor_column, 3);

        engine.on_input(b"\x7f", Some(&row("$ l", 3)), now);
        let overlay = engine.overlay().expect("drawn");
        assert_eq!(overlay.cursor_column, 2);
        assert!(overlay.cells.contains(&(2, PredictedCell::Blank)));

        // The next one would erase the prompt, which the remote side refuses.
        engine.on_input(b"\x7f", Some(&row("$ l", 3)), now);
        assert!(!engine.has_pending());
    }

    #[test]
    fn erasing_leaves_what_follows_the_typed_text_to_the_shell() {
        let (mut engine, now) = engine_at(&row("> ", 2), true);
        engine.on_input(b"g", Some(&row("> ", 2)), now);
        // Echoed, with a suggestion after it and a prompt at the right edge.
        let suggested = row("> git status   main", 3);
        engine.on_output(Some(&suggested), now);

        // Whether the shell pulls the rest along or draws something else
        // there cannot be told from here, so only the erased cell changes.
        engine.on_input(b"\x7f", Some(&suggested), now);
        let overlay = engine.overlay().expect("drawn");
        assert_eq!(overlay.cells, [(2, PredictedCell::Blank)]);
        assert_eq!(overlay.cursor_column, 2);

        engine.on_output(Some(&row(&format!("{:<15}main", ">"), 2)), now);
        assert!(!engine.has_pending());
    }

    #[test]
    fn a_backspace_echo_confirms_the_erasure() {
        let (mut engine, now) = engine_after_first_echo();
        engine.on_input(b"\x7f", Some(&row("$ l", 3)), now);

        engine.on_output(Some(&row("$ ", 2)), now);
        assert!(!engine.has_pending());
        engine.on_input(b"x", Some(&row("$ ", 2)), now);
        // Nothing typed is left on the row, so nothing on it shows that this
        // is still the prompt that echoed.
        assert_eq!(engine.overlay(), None);
        engine.on_output(Some(&row("$ x", 3)), now);
        engine.on_input(b"y", Some(&row("$ x", 3)), now);
        assert_eq!(typed_cells(&engine.overlay().expect("drawn")), "y");
    }

    #[test]
    fn arrows_move_only_within_what_was_typed() {
        let (mut engine, now) = engine_after_first_echo();
        engine.on_input(b"s", Some(&row("$ l", 3)), now);
        engine.on_input(b"\x1b[D", Some(&row("$ l", 3)), now);
        assert_eq!(engine.overlay().expect("drawn").cursor_column, 3);
        engine.on_input(b"\x1bOD", Some(&row("$ l", 3)), now);
        assert_eq!(engine.overlay().expect("drawn").cursor_column, 2);
        engine.on_input(b"\x1b[C", Some(&row("$ l", 3)), now);
        assert_eq!(engine.overlay().expect("drawn").cursor_column, 3);

        let (mut at_the_left_end, now) = engine_after_first_echo();
        at_the_left_end.on_input(b"\x1b[D", Some(&row("$ l", 3)), now);
        at_the_left_end.on_input(b"\x1b[D", Some(&row("$ l", 3)), now);
        assert!(!at_the_left_end.has_pending());

        let (mut at_the_right_end, now) = engine_after_first_echo();
        at_the_right_end.on_input(b"\x1b[C", Some(&row("$ l", 3)), now);
        assert!(!at_the_right_end.has_pending());
    }

    #[test]
    fn typing_before_other_text_takes_the_cell_and_leaves_the_rest_to_the_shell() {
        //                0123456789012345678
        let before = row("$ dc           main", 2);
        let (mut engine, now) = engine_at(&before, true);
        engine.on_input(b"a", Some(&before), now);
        let after_a = row("$ adc          main", 3);
        engine.on_output(Some(&after_a), now);

        // Whether the shell pushes "dc" along or redraws it cannot be told
        // from here, so only the typed character is drawn.
        engine.on_input(b"b", Some(&after_a), now);
        let overlay = engine.overlay().expect("drawn");
        assert_eq!(overlay.cells, [(3, PredictedCell::Typed('b'))]);
        assert_eq!(overlay.cursor_column, 4);

        // This shell pushed it along, and the guess still holds.
        engine.on_output(Some(&row("$ abdc         main", 4)), now);
        assert!(!engine.has_pending());
    }

    #[test]
    fn typing_inside_what_was_typed_pushes_only_that_along() {
        let mut shown = row("$ ", 2);
        let (mut engine, now) = engine_at(&shown, true);
        for (text, column, input) in [("$ a", 3, "a"), ("$ ac", 4, "c"), ("$ ac", 3, "\x1b[D")] {
            engine.on_input(input.as_bytes(), Some(&shown), now);
            shown = row(&format!("{text}            main"), column);
            engine.on_output(Some(&shown), now);
        }

        engine.on_input(b"b", Some(&shown), now);
        let overlay = engine.overlay().expect("drawn");
        assert_eq!(
            overlay.cells,
            [
                (3, PredictedCell::Typed('b')),
                (4, PredictedCell::Moved { from_column: 3 }),
            ]
        );
        assert_eq!(overlay.cursor_column, 4);

        engine.on_output(Some(&row("$ abc           main", 4)), now);
        assert!(!engine.has_pending());
    }

    #[test]
    fn a_suggestion_after_the_cursor_does_not_stop_the_guessing() {
        let (mut engine, now) = engine_at(&row("> ", 2), true);
        engine.on_input(b"g", Some(&row("> ", 2)), now);
        // The shell echoes the character and shows a suggestion after it.
        engine.on_output(Some(&row("> git status", 3)), now);

        // The typed character takes the cell under the cursor. What follows
        // it is the shell's to redraw, so it is left as it is: pushed along
        // it would read "giit status".
        engine.on_input(b"i", Some(&row("> git status", 3)), now);
        let overlay = engine.overlay().expect("drawn");
        assert_eq!(overlay.cells, [(3, PredictedCell::Typed('i'))]);
        assert_eq!(overlay.cursor_column, 4);

        // The echo arrives with the suggestion redrawn in place.
        engine.on_output(Some(&row("> git status", 4)), now);
        assert!(!engine.has_pending());
        assert_eq!(engine.overlay(), None);

        // A character the suggestion did not have is drawn the same way, and
        // the shell putting another suggestion after it confirms it.
        engine.on_input(b"v", Some(&row("> git status", 4)), now);
        assert_eq!(
            engine.overlay().expect("drawn").cells,
            [(4, PredictedCell::Typed('v'))]
        );
        engine.on_output(Some(&row("> give", 5)), now);
        assert!(!engine.has_pending());
        engine.on_input(b"e", Some(&row("> give", 5)), now);
        assert!(engine.overlay().is_some(), "still unlocked");
    }

    #[test]
    fn a_row_filled_with_what_was_typed_takes_no_more_guesses() {
        let (mut engine, now) = engine_at(&row("$ ", 2), true);
        // Spaces up to the last column, each echoed, then back to the start.
        let mut text = "$ ".to_string();
        for _ in 0..WIDTH - 3 {
            engine.on_input(b" ", Some(&row(&text, text.len())), now);
            text.push(' ');
            engine.on_output(Some(&row(&text, text.len())), now);
        }
        assert_eq!(text.len(), WIDTH - 1);
        for column in (2..WIDTH - 1).rev() {
            engine.on_input(b"\x1b[D", Some(&row(&text, column + 1)), now);
            engine.on_output(Some(&row(&text, column)), now);
        }

        // There is no room left on the row for another character: one more
        // would push the last of them off it.
        engine.on_input(b"x", Some(&row(&text, 2)), now);
        engine.on_input(b"y", Some(&row(&text, 2)), now);
        let echoed = format!("$ xy{}", " ".repeat(WIDTH - 4));
        engine.on_output(Some(&row(&echoed[..WIDTH], 4)), now);
        assert_eq!(engine.overlay(), None);
    }

    #[test]
    fn time_spent_unseen_is_not_measured_as_the_round_trip() {
        let (mut engine, start) = engine_at(&row("$ ", 2), false);
        // Nobody draws the terminal: the echo of "l" is only looked at when
        // the next key is typed, a long while after it arrived.
        engine.on_input(b"l", Some(&row("$ ", 2)), start);
        let later = start + Duration::from_secs(5);
        engine.on_input(b"s", Some(&row("$ l", 3)), later);
        engine.on_output(Some(&row("$ ls", 4)), later + Duration::from_millis(5));
        engine.on_input(
            b" ",
            Some(&row("$ ls", 4)),
            later + Duration::from_millis(5),
        );
        assert_eq!(
            engine.overlay(),
            None,
            "a fast echo is not guessed ahead of"
        );
    }

    #[test]
    fn a_guess_past_its_time_is_dropped_when_the_row_is_next_looked_at() {
        let (mut engine, start) = engine_after_first_echo();
        engine.on_input(b"s", Some(&row("$ l", 3)), start);
        assert!(engine.overlay().is_some());

        // No timer ran, as for a terminal nobody draws.
        engine.on_output(Some(&row("$ l", 3)), start + Duration::from_secs(4));
        assert_eq!(engine.overlay(), None);
        assert!(!engine.has_pending());
    }

    #[test]
    fn nothing_is_guessed_in_the_last_column() {
        let (mut in_the_last_column, now) = engine_at(&row("$ ", WIDTH - 1), true);
        in_the_last_column.on_input(b"a", Some(&row("$ ", WIDTH - 1)), now);
        assert!(!in_the_last_column.has_pending());

        let (mut one_before_the_last, now) = engine_at(&row("$ ", WIDTH - 2), true);
        one_before_the_last.on_input(b"a", Some(&row("$ ", WIDTH - 2)), now);
        assert!(one_before_the_last.has_pending());

        let (mut cursor_outside_the_row, now) = engine_at(&row("$ ", WIDTH), true);
        cursor_outside_the_row.on_input(b"a", Some(&row("$ ", WIDTH)), now);
        assert!(!cursor_outside_the_row.has_pending());
    }

    #[test]
    fn a_resized_row_clears_everything() {
        let (mut engine, now) = engine_after_first_echo();
        engine.on_input(b"s", Some(&row("$ l", 3)), now);

        let mut narrower = row("$ l", 3);
        narrower.characters.truncate(WIDTH - 1);
        engine.on_output(Some(&narrower), now);
        assert!(!engine.has_pending());
    }

    #[test]
    fn the_guess_past_the_limit_clears_everything() {
        let mut wide = row("$ ", 2);
        wide.characters.resize(200, ' ');
        let (mut engine, now) = engine_at(&wide, true);
        for _ in 0..MAX_PENDING {
            engine.on_input(b"a", Some(&wide), now);
        }
        let followed = engine.line.followed.as_ref().expect("followed");
        assert_eq!(followed.pending.len(), MAX_PENDING);

        engine.on_input(b"a", Some(&wide), now);
        assert!(!engine.has_pending());
    }

    #[test]
    fn a_guess_is_given_up_on_between_half_a_second_and_three() {
        let milliseconds = Duration::from_millis;

        // No round trip measured yet: the longest wait.
        let (mut unmeasured, start) = engine_at(&row("$ ", 2), true);
        unmeasured.on_input(b"a", Some(&row("$ ", 2)), start);
        unmeasured.on_output(Some(&row("$ ", 2)), start + milliseconds(2999));
        assert!(unmeasured.has_pending());
        unmeasured.on_output(Some(&row("$ ", 2)), start + milliseconds(3000));
        assert!(!unmeasured.has_pending());

        // A 10 ms round trip would give 175 ms: held up to the half second.
        let (mut fast, start) = engine_at(&row("$ ", 2), true);
        fast.on_input(b"l", Some(&row("$ ", 2)), start);
        fast.on_output(Some(&row("$ l", 3)), start + milliseconds(10));
        fast.on_input(b"s", Some(&row("$ l", 3)), start);
        fast.on_output(Some(&row("$ l", 3)), start + milliseconds(499));
        assert!(fast.has_pending());
        fast.on_output(Some(&row("$ l", 3)), start + milliseconds(500));
        assert!(!fast.has_pending());

        // A 400 ms round trip gives 1150 ms.
        let (mut slow, start) = engine_at(&row("$ ", 2), true);
        slow.on_input(b"l", Some(&row("$ ", 2)), start);
        slow.on_output(Some(&row("$ l", 3)), start + milliseconds(400));
        slow.on_input(b"s", Some(&row("$ l", 3)), start);
        slow.on_output(Some(&row("$ l", 3)), start + milliseconds(1149));
        assert!(slow.has_pending());
        slow.on_output(Some(&row("$ l", 3)), start + milliseconds(1150));
        assert!(!slow.has_pending());

        // A 5 s round trip would give 12.65 s: cut to three.
        let (mut slowest, start) = engine_at(&row("$ ", 2), true);
        slowest.on_input(b"l", Some(&row("$ ", 2)), start);
        slowest.on_output(Some(&row("$ l", 3)), start + milliseconds(5000));
        slowest.on_input(b"s", Some(&row("$ l", 3)), start);
        slowest.on_output(Some(&row("$ l", 3)), start + milliseconds(2999));
        assert!(slowest.has_pending());
        slowest.on_output(Some(&row("$ l", 3)), start + milliseconds(3000));
        assert!(!slowest.has_pending());
    }

    fn gate_after(samples: &[u64]) -> RoundTripGate {
        let mut gate = RoundTripGate::default();
        for sample in samples {
            gate.sample(Duration::from_millis(*sample));
        }
        gate
    }

    #[test]
    fn automatic_mode_turns_on_for_a_slow_echo_and_off_after_four_fast_ones() {
        assert!(!gate_after(&[29]).slow);
        assert!(gate_after(&[30]).slow);
        // One sample of 50 ms is enough even when the average stays low.
        assert!(!gate_after(&[0, 0, 0, 49]).slow);
        assert!(gate_after(&[0, 0, 0, 50]).slow);

        assert!(gate_after(&[400, 29, 29, 29]).slow);
        assert!(!gate_after(&[400, 29, 29, 29, 29]).slow);
        // A sample of 30 ms is not fast, and starts the count again.
        assert!(gate_after(&[400, 29, 29, 29, 30, 29, 29, 29]).slow);
        // Once off, a fast sample does not bring the old average back.
        assert!(!gate_after(&[400, 29, 29, 29, 29, 29]).slow);
        assert!(gate_after(&[400, 29, 29, 29, 29, 50]).slow);
    }

    #[test]
    fn automatic_mode_draws_only_while_the_echo_is_slow() {
        let (mut engine, start) = engine_at(&row("$ ", 2), false);
        engine.on_input(b"l", Some(&row("$ ", 2)), start);
        engine.on_output(Some(&row("$ l", 3)), start + Duration::from_millis(5));
        engine.on_input(b"s", Some(&row("$ l", 3)), start);
        assert_eq!(engine.overlay(), None);

        engine.on_output(Some(&row("$ ls", 4)), start + Duration::from_millis(80));
        engine.on_input(b" ", Some(&row("$ ls", 4)), start);
        assert!(engine.overlay().is_some());

        engine.set_always(true);
        assert!(engine.overlay().is_some());
    }
}

#[cfg(test)]
mod cursor_row_tests {
    use alacritty_terminal::event::VoidListener;
    use alacritty_terminal::grid::Dimensions;
    use alacritty_terminal::term::Config;
    use alacritty_terminal::vte::ansi::{Processor, StdSyncHandler};

    use super::*;

    struct Size;

    impl Dimensions for Size {
        fn total_lines(&self) -> usize {
            3
        }
        fn screen_lines(&self) -> usize {
            3
        }
        fn columns(&self) -> usize {
            8
        }
    }

    fn row_after(output: &str) -> Option<CursorRow> {
        let mut term = Term::new(Config::default(), &Size, VoidListener);
        Processor::<StdSyncHandler>::new().advance(&mut term, output.as_bytes());
        CursorRow::of(&term)
    }

    #[test]
    fn the_row_is_read_with_the_cursor_where_the_program_left_it() {
        let row = row_after("one\r\n$ ls").expect("a row");
        assert_eq!((row.line, row.column), (1, 4));
        assert_eq!(row.characters, "$ ls    ".chars().collect::<Vec<_>>());
    }

    #[test]
    fn a_tab_reads_as_the_blanks_it_shows() {
        let row = row_after("a\tb").expect("a row");
        assert_eq!(row.characters, "a      b".chars().collect::<Vec<_>>());
        assert_eq!(row_after("a\tb\x1b[1;4H").expect("a row").column, 3);
    }

    #[test]
    fn no_row_is_given_where_a_guess_could_not_be_trusted() {
        // A full-screen program, a hidden cursor, a wide character and a
        // combining mark in the row.
        assert_eq!(row_after("$ \x1b[?1049h"), None);
        assert_eq!(row_after("$ \x1b[?25l"), None);
        assert_eq!(row_after("$ \u{4e00}"), None);
        assert_eq!(row_after("$ e\u{301}"), None);
        // Text a program asked to be concealed.
        assert_eq!(row_after("$ \x1b[8msecret\x1b[0m"), None);
        assert!(row_after("$ \x1b[?25l\x1b[?25h").is_some());
    }

    #[test]
    fn a_row_is_another_one_once_the_screen_has_scrolled() {
        for scrolling_history in [0, 1, 2, 5, 1000] {
            // One line, and as many as bring the reused rows round again.
            for scrolled in (1..=20).chain([1003, 2006]) {
                let config = Config {
                    scrolling_history,
                    ..Config::default()
                };
                let mut term = Term::new(config, &Size, VoidListener);
                let mut parser = Processor::<StdSyncHandler>::new();
                parser.advance(&mut term, "\r\n".repeat(20).as_bytes());
                parser.advance(&mut term, b"one\r\n");
                let before = CursorRow::of(&term).expect("a row");
                parser.advance(&mut term, b"x\x08 \x08");
                assert_eq!(CursorRow::of(&term), Some(before.clone()));

                parser.advance(&mut term, "\r\n".repeat(scrolled - 1).as_bytes());
                parser.advance(&mut term, b"two\r\n");
                let after = CursorRow::of(&term).expect("a row");
                assert_eq!(
                    (after.line, after.column, &after.characters),
                    (before.line, before.column, &before.characters)
                );
                assert_ne!(
                    after.identity, before.identity,
                    "{scrolled} lines with a history of {scrolling_history}"
                );
            }
        }
    }

    #[test]
    fn a_row_is_another_one_though_the_lines_above_all_read_the_same() {
        for scrolling_history in [0, 1, 5] {
            let config = Config {
                scrolling_history,
                ..Config::default()
            };
            let mut term = Term::new(config, &Size, VoidListener);
            let mut parser = Processor::<StdSyncHandler>::new();
            parser.advance(&mut term, "same\r\n".repeat(20).as_bytes());
            let before = CursorRow::of(&term).expect("a row");
            for _ in 0..2 {
                parser.advance(&mut term, b"same\r\n");
                let after = CursorRow::of(&term).expect("a row");
                assert_ne!(after.identity, before.identity);
            }
        }
    }

    #[test]
    fn no_row_is_given_beside_text_in_the_colour_of_its_background() {
        for hidden in [
            "\x1b[30;40m",
            "\x1b[38;5;0;40m",
            "\x1b[38;2;1;2;3;48;2;1;2;3m",
        ] {
            // As the style text is written in, and as what is on the row.
            assert_eq!(row_after(&format!("$ {hidden}")), None);
            assert_eq!(row_after(&format!("$ {hidden}pw\x1b[0m")), None);
            assert!(row_after(&format!("$ {hidden}  \x1b[0m")).is_some());
        }
        assert!(row_after("$ \x1b[31;40mred").is_some());
    }

    #[test]
    fn no_row_is_given_while_the_history_is_scrolled_into_view() {
        let mut term = Term::new(Config::default(), &Size, VoidListener);
        Processor::<StdSyncHandler>::new().advance(&mut term, b"1\r\n2\r\n3\r\n4\r\n$ ");
        assert!(CursorRow::of(&term).is_some());
        term.scroll_display(alacritty_terminal::grid::Scroll::Delta(1));
        assert_eq!(CursorRow::of(&term), None);
    }
}

#[cfg(test)]
mod apply_tests {
    use alacritty_terminal::index::{Line, Point};

    use super::*;

    fn screen(rows: &[&str]) -> Vec<IndexedCell> {
        rows.iter()
            .enumerate()
            .flat_map(|(line, text)| {
                text.chars()
                    .enumerate()
                    .map(move |(column, character)| IndexedCell {
                        point: Point::new(Line(line as i32 - 1), Column(column)),
                        cell: Cell {
                            c: character,
                            flags: if character == 'B' {
                                Flags::BOLD
                            } else {
                                Flags::empty()
                            },
                            ..Cell::default()
                        },
                    })
            })
            .collect()
    }

    fn text(cells: &[IndexedCell]) -> String {
        cells.iter().map(|cell| cell.cell.c).collect()
    }

    #[test]
    fn guesses_are_drawn_into_the_cursor_row_only() {
        // The first row is one line into the scrollback.
        let mut cells = screen(&["old   ", "$ aBc ", "below "]);
        let overlay = PredictionOverlay {
            line: 0,
            cells: vec![
                (2, PredictedCell::Typed('x')),
                (3, PredictedCell::Moved { from_column: 2 }),
                (4, PredictedCell::Moved { from_column: 3 }),
                (5, PredictedCell::Moved { from_column: 4 }),
            ],
            cursor_column: 3,
        };
        assert_eq!(overlay.apply(&mut cells, Flags::UNDERLINE), Some('a'));
        assert_eq!(text(&cells), "old   $ xaBcbelow ");
        // Only the guess is marked; a cell that moved keeps its own look.
        assert_eq!(cells[8].cell.flags, Flags::UNDERLINE);
        assert_eq!(cells[9].cell.flags, Flags::empty());
        assert_eq!(cells[10].cell.flags, Flags::BOLD);
    }

    #[test]
    fn an_erased_cell_is_drawn_blank() {
        let mut cells = screen(&["", "$ ab  "]);
        let overlay = PredictionOverlay {
            line: 0,
            cells: vec![(3, PredictedCell::Blank)],
            cursor_column: 3,
        };
        assert_eq!(overlay.apply(&mut cells, Flags::DIM), Some(' '));
        assert_eq!(text(&cells), "$ a   ");
    }

    #[test]
    fn a_row_that_is_not_on_screen_in_full_is_left_alone() {
        let overlay = PredictionOverlay {
            line: 5,
            cells: vec![(0, PredictedCell::Typed('x'))],
            cursor_column: 1,
        };
        let mut cells = screen(&["old   ", "$     "]);
        assert_eq!(overlay.apply(&mut cells, Flags::empty()), None);
        assert_eq!(text(&cells), "old   $     ");

        // The row starts past its first column: cells cut off at the left.
        let mut cut: Vec<IndexedCell> = screen(&["", "$ ab"]).split_off(1);
        let overlay = PredictionOverlay { line: 0, ..overlay };
        assert_eq!(overlay.apply(&mut cut, Flags::empty()), None);
        assert_eq!(text(&cut), " ab");
        assert_eq!(overlay.apply(&mut [], Flags::empty()), None);
    }
}

/// Sequences played through a real terminal.
#[cfg(test)]
mod proof_tests {
    use alacritty_terminal::event::VoidListener;
    use alacritty_terminal::grid::Dimensions;
    use alacritty_terminal::term::Config;
    use alacritty_terminal::vte::ansi::{Processor, StdSyncHandler};

    use super::*;

    const LINES: usize = 4;
    const COLUMNS: usize = 40;

    struct Size;

    impl Dimensions for Size {
        fn total_lines(&self) -> usize {
            LINES
        }
        fn screen_lines(&self) -> usize {
            LINES
        }
        fn columns(&self) -> usize {
            COLUMNS
        }
    }

    struct Session {
        term: Term<VoidListener>,
        parser: Processor<StdSyncHandler>,
        engine: PredictiveEcho,
        start: Instant,
        /// The time every step's is counted from, in milliseconds.
        origin: u64,
    }

    impl Session {
        fn new() -> Self {
            Self::with_history(1000)
        }

        fn with_history(scrolling_history: usize) -> Self {
            let config = Config {
                scrolling_history,
                ..Config::default()
            };
            Self {
                term: Term::new(config, &Size, VoidListener),
                parser: Processor::new(),
                engine: PredictiveEcho::new(true),
                start: Instant::now(),
                origin: 0,
            }
        }

        /// A session in which everything sent so far was answered, 40 ms after
        /// it was sent, and `prompt` has just been waiting for ten seconds.
        fn at(prompt: &str) -> Self {
            Self::with_history(1000).brought_to(prompt)
        }

        fn brought_to(mut self, prompt: &str) -> Self {
            self.output(0, "$ ");
            self.key(500, "a");
            self.output(540, "a");
            self.key(600, "\r");
            self.output(640, "\r\n$ ");
            self.key(1000, "b");
            self.output(1040, "b");
            self.key(1100, "\r");
            self.output(1140, &format!("\r\n{prompt}"));
            self.origin = 11_140;
            self
        }

        fn at_time(&self, milliseconds: u64) -> Instant {
            self.start + Duration::from_millis(self.origin + milliseconds)
        }

        /// The typed characters drawn, or `None` when nothing is.
        fn drawn(&self) -> Option<String> {
            Some(
                self.engine
                    .overlay()?
                    .cells
                    .iter()
                    .filter_map(|(_, cell)| match cell {
                        PredictedCell::Typed(character) => Some(*character),
                        _ => None,
                    })
                    .collect(),
            )
        }

        fn look(&mut self, milliseconds: u64) -> Option<String> {
            let row = CursorRow::of(&self.term);
            self.engine
                .on_output(row.as_ref(), self.at_time(milliseconds));
            self.drawn()
        }

        fn key(&mut self, milliseconds: u64, input: &str) -> Option<String> {
            let row = CursorRow::of(&self.term);
            self.engine
                .on_input(input.as_bytes(), row.as_ref(), self.at_time(milliseconds));
            self.look(milliseconds)
        }

        fn output(&mut self, milliseconds: u64, output: &str) -> Option<String> {
            self.parser.advance(&mut self.term, output.as_bytes());
            self.look(milliseconds)
        }

        /// Types each character of a hidden line 50 ms after the one before,
        /// and checks that none of them is drawn.
        fn hidden_keys(&mut self, milliseconds: u64, typed: &str) {
            for (index, character) in typed.chars().enumerate() {
                let at = milliseconds + index as u64 * 50;
                assert_eq!(self.key(at, &character.to_string()), None, "{character:?}");
            }
        }

        /// Whether `typed` is drawn ahead at the prompt the cursor is at, once
        /// its first character has come back.
        fn draws_ahead(&mut self, milliseconds: u64, typed: &str) -> bool {
            let mut characters = typed.chars();
            let first = characters.next().expect("a first character").to_string();
            assert_eq!(self.key(milliseconds, &first), None);
            assert_eq!(self.output(milliseconds + 40, &first), None);
            let rest: String = characters.collect();
            let mut drawn = None;
            for character in rest.chars() {
                drawn = self.key(milliseconds + 50, &character.to_string());
            }
            assert!(drawn.is_none() || drawn.as_deref() == Some(rest.as_str()));
            drawn.is_some()
        }
    }

    const BACKSPACE: &str = "\x7f";
    const LEFT: &str = "\x1b[D";
    const RIGHT: &str = "\x1b[C";
    const ERASED: &str = "\x08 \x08";

    #[test]
    fn an_echoing_line_is_drawn_ahead_from_its_second_character_on() {
        let mut session = Session::at("$ ");
        assert_eq!(session.key(0, "l"), None);
        assert_eq!(session.key(20, "s"), None);
        // The first letter coming back brings out what was typed after it.
        assert_eq!(session.output(40, "l").as_deref(), Some("s"));
        assert_eq!(session.key(50, " ").as_deref(), Some("s "));
        assert_eq!(session.output(60, "s").as_deref(), Some(" "));
        assert_eq!(session.output(90, " "), None);
        assert_eq!(session.key(100, "x").as_deref(), Some("x"));
        assert_eq!(session.output(140, "x"), None);

        // Enter ends it, and the next line is drawn ahead the same way.
        assert_eq!(session.key(200, "y").as_deref(), Some("y"));
        assert_eq!(session.key(210, "\r"), None);
        session.output(240, "y");
        session.output(250, "\r\nfile\r\n$ ");
        assert!(session.draws_ahead(1000, "pwd"));
    }

    #[test]
    fn an_echo_later_than_any_expiry_does_not_unlock_a_hidden_line() {
        for stall in [900, 3300] {
            // Measured at 40 ms, so that a guess is given up on after 500 ms.
            let mut session = Session::at("$ ");
            for (index, character) in "sudo -".chars().enumerate() {
                let at = index as u64 * 100;
                session.key(at, &character.to_string());
                session.output(at + 40, &character.to_string());
            }
            assert_eq!(session.key(1000, "s").as_deref(), Some("s"));
            assert_eq!(session.key(1050, "\r"), None);
            session.hidden_keys(1000 + stall - 200, "sec");
            assert_eq!(session.output(1000 + stall, "s"), None);
            session.hidden_keys(1010 + stall, "ret");
        }
    }

    #[test]
    fn an_echo_later_than_any_expiry_does_not_unlock_an_engine_that_measured_nothing() {
        let mut session = Session::new();
        session.output(0, "$ sudo -");
        session.key(0, "s");
        session.key(50, "\r");
        session.hidden_keys(3100, "se");
        assert_eq!(session.output(3300, "s"), None);
    }

    #[test]
    fn a_letter_typed_erased_and_typed_again_is_answered_one_key_at_a_time() {
        let mut session = Session::at("$ ");
        for (index, character) in "sudo -".chars().enumerate() {
            let at = index as u64 * 100;
            session.key(at, &character.to_string());
            session.output(at + 40, &character.to_string());
        }
        session.key(1000, "s");
        session.key(1010, BACKSPACE);
        session.key(1020, "s");
        // The first of the two: the other is still on its way.
        assert_eq!(session.output(1040, "s").as_deref(), Some("s"));
        assert_eq!(session.key(1045, "\r"), None);
        session.output(1050, ERASED);
        for (at, character) in [(1052, "s"), (1054, "e"), (1056, "c")] {
            assert_eq!(session.key(at, character), None);
        }
        assert_eq!(session.output(1060, "s"), None);
        session.hidden_keys(1070, "ret");
    }

    #[test]
    fn a_cursor_moved_back_and_forth_is_answered_one_key_at_a_time() {
        let mut session = Session::at("$ ");
        session.key(144, "s");
        session.key(171, LEFT);
        session.key(313, RIGHT);
        session.output(322, "s");
        session.output(323, "\x1b[D");
        session.key(373, "\r");
        for (at, character) in [(387, "s"), (424, "s"), (448, "e")] {
            assert_eq!(session.key(at, character), None);
        }
        assert_eq!(session.output(462, "\x1b[C"), None);
        session.hidden_keys(470, "cret");
    }

    #[test]
    fn a_letter_that_was_erased_again_is_not_proven_by_the_mask_shown_for_it() {
        for (prompt, first, mask) in [("Password: ", "h", "*"), ("PIN: ", "4", " ")] {
            let mut session = Session::at(prompt);
            assert_eq!(session.key(0, first), None);
            assert_eq!(session.key(10, BACKSPACE), None);
            assert_eq!(session.key(20, mask), None);
            assert_eq!(session.key(30, "x"), None);
            assert_eq!(session.key(35, "y"), None);
            assert_eq!(session.output(40, mask), None, "{prompt:?}");
            session.hidden_keys(60, "z7");
        }
    }

    #[test]
    fn a_prompt_that_scrolled_into_place_does_not_inherit_the_unlocked_state() {
        // With room left in the history, and with it full.
        for history in [1000, 0, 1, 3] {
            let mut session = Session::with_history(history).brought_to("$ job");
            session.output(0, "\r\n\r\n\r\n> ");
            session.key(4000, "a");
            session.output(4040, "a");
            assert_eq!(session.key(4050, "b").as_deref(), Some("b"));
            session.output(4060, "b");
            for at in [4100, 4200] {
                session.key(at, BACKSPACE);
                session.output(at + 40, ERASED);
            }
            session.output(60_000, "Enter passphrase:\r\n");
            session.hidden_keys(61_000, "hunter2");
        }
    }

    #[test]
    fn a_label_put_after_the_cursor_does_not_leave_an_emptied_line_unlocked() {
        let mut session = Session::at("> ");
        session.key(0, "a");
        session.output(40, "a");
        session.key(100, BACKSPACE);
        session.output(140, ERASED);
        session.output(1000, "\x1b[s   (password, hidden)\x1b[u");
        session.hidden_keys(2000, "hunter2");
    }

    #[test]
    fn input_hidden_by_its_colour_is_not_drawn() {
        for style in ["\x1b[30;40m", "\x1b[38;5;0;40m", "\x1b[8m"] {
            let mut session = Session::at(&format!("Password: {style}"));
            assert_eq!(session.key(0, "h"), None);
            assert_eq!(session.output(40, "h"), None);
            assert_eq!(session.key(100, "u"), None, "{style:?}");

            // Hidden text stays hidden once the style has been put back.
            let mut session = Session::at(&format!("{style}secret\x1b[0m "));
            assert_eq!(session.key(0, "h"), None);
            assert_eq!(session.output(40, "h"), None);
            assert_eq!(session.key(100, "u"), None, "{style:?}");
        }
    }

    #[test]
    fn an_engine_started_while_keys_are_on_their_way_does_not_trust_their_echoes() {
        let mut session = Session::new();
        // "s" and Enter were sent before the setting was turned on.
        session.output(0, "$ sudo -");
        assert_eq!(session.key(200, "s"), None);
        assert_eq!(session.key(220, "e"), None);
        assert_eq!(session.output(240, "s"), None);

        // Nor when a program prints a line before those echoes arrive.
        let mut session = Session::new();
        session.output(0, "$ sudo -");
        session.output(100, "\r\nmail\r\n$ sudo -");
        assert_eq!(session.key(1000, "s"), None);
        assert_eq!(session.output(1040, "s"), None);
        session.hidden_keys(1050, &"secret"[1..]);
    }

    #[test]
    fn a_new_engine_draws_ahead_after_one_line_was_seen_to_come_back() {
        let mut session = Session::new();
        session.output(0, "$ ");
        assert!(!session.draws_ahead(1000, "pwd"));
        session.output(1100, "wd");
        session.key(1200, "\r");
        session.output(1240, "\r\n$ ");
        assert!(!session.draws_ahead(2000, "ls"));
        session.output(2100, "s");
        session.key(2200, "\r");
        session.output(2240, "\r\n$ ");
        assert!(session.draws_ahead(3000, "ls"));
    }

    #[test]
    fn a_line_begun_before_its_prompt_appeared_is_not_drawn_ahead() {
        let mut session = Session::at("$ ");
        session.key(0, "\r");
        assert_eq!(session.key(10, "p"), None);
        session.output(40, "\r\n$ ");
        assert_eq!(session.output(50, "p"), None);
        session.hidden_keys(5000, "w");
        session.output(5040, "w");
        session.hidden_keys(5050, "d");

        session.output(5200, "d");
        session.key(6000, "\r");
        session.output(6040, "\r\n$ ");
        assert!(session.draws_ahead(7000, "ls"));
    }

    #[test]
    fn a_line_begun_the_moment_its_prompt_appeared_is_not_drawn_ahead() {
        for (wait, drawn) in [(0, false), (149, false), (150, true)] {
            let mut session = Session::at("$ ");
            session.key(0, "\r");
            session.output(40, "\r\n$ ");
            assert_eq!(session.draws_ahead(40 + wait, "ls"), drawn, "{wait} ms");
        }
    }

    #[test]
    fn typing_ahead_across_lines_locks_until_a_pause_and_a_new_row() {
        let typed_ahead = || {
            let mut session = Session::at("$ ");
            session.key(0, "\r");
            session.key(10, "\r");
            session
        };

        let mut session = typed_ahead();
        session.output(40, "\r\n$ ");
        session.output(50, "\r\n$ ");
        assert!(!session.draws_ahead(3009, "ls"));

        let mut session = typed_ahead();
        session.output(40, "\r\n$ ");
        session.output(50, "\r\n$ ");
        assert!(session.draws_ahead(3010, "ls"));

        // However long the pause, a row that never changed answers nothing.
        let mut session = typed_ahead();
        assert!(!session.draws_ahead(60_000, "ls"));
    }

    #[test]
    fn an_echo_that_outlasts_the_pause_after_typing_ahead_is_still_no_proof() {
        // "s", Enter, "sudo -s", Enter, and then the connection stalls.
        let mut session = Session::at("$ ");
        for (index, character) in "s\rsudo -s\r".chars().enumerate() {
            session.key(index as u64 * 10, &character.to_string());
        }
        session.output(4000, "s\r\n$ sudo -");
        assert_eq!(session.key(8000, "s"), None);
        assert_eq!(session.output(8040, "s"), None);
        session.hidden_keys(8050, &"secret"[1..]);
    }

    #[test]
    fn a_line_printed_while_enter_is_on_its_way_does_not_answer_the_keys_before_it() {
        let mut session = Session::at("$ sudo -");
        session.key(0, "s");
        session.key(50, "\r");
        // A program in the background prints; the shell has read neither key.
        session.output(60, "\r\nmail\r\n$ sudo -");
        assert_eq!(session.key(1000, "s"), None);
        assert_eq!(session.output(1040, "s"), None);
        session.hidden_keys(1050, &"secret"[1..]);

        // A letter that is not among those still on their way settles it.
        let mut session = Session::at("$ sudo -");
        session.key(0, "s");
        session.key(50, "\r");
        session.output(60, "s\r\n$ ");
        assert!(session.draws_ahead(1000, "ls"));
    }

    #[test]
    fn a_shell_that_draws_its_line_again_prints_the_letters_answered_before_too() {
        let mut session = Session::at("$ ");
        for (at, character) in [(0, "s"), (100, "u")] {
            session.key(at, character);
            session.output(at + 40, character);
        }
        session.output(200, "\r\nmail\r\n$ ");
        session.key(1000, "d");
        session.key(1010, "\r");
        session.output(1020, "\r\nmail\r\n$ ");
        for (at, character) in [(2000, "s"), (2010, "u"), (2020, "d"), (2030, "o")] {
            assert_eq!(session.key(at, character), None);
        }
        assert_eq!(session.output(2040, "\r$ sud"), None);
    }

    #[test]
    fn input_that_cannot_be_modelled_locks_the_rest_of_the_line_only() {
        for input in ["\t", "\x1b[A", "\x17", "ab", "\x1b[200~ab\x1b[201~", "é"] {
            let mut session = Session::at("$ ");
            assert!(session.draws_ahead(0, "xy"));
            session.output(60, "y");
            assert_eq!(session.key(200, input), None, "{input:?}");
            session.output(240, "z");
            session.hidden_keys(5000, "p");
            session.output(5040, "p");
            session.hidden_keys(5050, "wd");
            session.output(5140, "wd");
            session.key(9000, "\r");
            session.output(9040, "\r\n$ ");
            assert!(session.draws_ahead(10_000, "ls"), "{input:?}");
        }
    }

    #[test]
    fn a_completion_not_seen_before_enter_keeps_the_next_line_locked() {
        let mut session = Session::at("$ cd ");
        session.key(0, "\t");
        session.key(10, "\r");
        session.output(20, "\r\nmail\r\n$ cd ");
        assert_eq!(session.key(1000, "s"), None);
        assert_eq!(session.output(1040, "s"), None);
        session.hidden_keys(1050, &"secret"[1..]);

        // A line that comes back in full shows that it has been answered.
        let mut session = Session::at("$ cd ");
        session.key(0, "\t");
        session.key(10, "\r");
        session.output(40, "src\r\n$ ");
        assert!(!session.draws_ahead(1000, "ls"));
        session.output(1100, "s");
        session.key(1200, "\r");
        session.output(1240, "\r\n$ ");
        assert!(session.draws_ahead(2000, "ls"));
    }

    #[test]
    fn a_line_a_program_printed_does_not_answer_a_completion() {
        let mut session = Session::at("$ cd ");
        session.key(0, "\t");
        session.output(10, "\r\nmail\r\n$ cd ");
        session.key(20, "\r");
        session.output(30, "\r\nmail\r\n$ cd ");
        assert_eq!(session.key(1000, "s"), None);
        assert_eq!(session.output(1040, "s"), None);
        session.hidden_keys(1050, &"secret"[1..]);
    }

    #[test]
    fn a_row_that_changed_elsewhere_than_at_the_cursor_does_not_answer_a_completion() {
        for (prompt, change) in [
            ("$ cd ", "\x1b[s   (note)\x1b[u"),
            ("9:00 $ cd ", "\r9:01 $ cd "),
            ("$ cd ", "\r\x1b[K$ "),
            ("$ cd ", "\r(main) $ cd "),
        ] {
            let mut session = Session::at(prompt);
            session.key(0, "\t");
            session.output(10, change);
            session.key(20, "\r");
            session.output(30, "\r\nmail\r\n$ cd ");
            assert_eq!(session.key(1000, "s"), None);
            assert_eq!(session.output(1040, "s"), None);
            session.hidden_keys(1050, &"secret"[1..]);
        }

        // The answer still counts when it comes after such a change.
        let mut session = Session::at("$ cd ");
        session.key(0, "\t");
        session.output(10, "\x1b[s   (note)\x1b[u");
        session.output(40, "src");
        session.key(100, "\r");
        session.output(140, "\r\n$ ");
        assert!(session.draws_ahead(1000, "ls"));
    }

    #[test]
    fn what_a_completion_put_in_is_drawn_again_with_the_line() {
        let mut session = Session::at("$ ");
        session.key(0, "s");
        session.output(40, "s");
        session.key(100, "\x1b[A");
        session.output(140, "\r$ ss");
        session.key(1000, "e");
        session.key(1010, "\r");
        session.output(1020, "\r\nmail\r\n$ ");
        session.hidden_keys(2000, "sses");
        // The answer to the "e" of the line before.
        assert_eq!(session.output(2200, "\r$ sse"), None);
        session.hidden_keys(2300, "t");
    }

    #[test]
    fn the_rest_of_a_prompt_does_not_answer_a_completion_asked_for_in_the_middle_of_it() {
        let mut session = Session::at("$ ");
        session.output(0, "\r\n$");
        session.key(2, "\t");
        session.output(4, " ");
        session.key(200, "\r");
        session.output(210, "\r\nmail\r\n$ ");
        assert_eq!(session.key(1000, "s"), None);
        assert_eq!(session.output(1040, "s"), None);
        session.hidden_keys(1050, &"secret"[1..]);
    }

    #[test]
    fn a_completion_asked_for_on_the_next_line_already_is_not_answered_by_the_first() {
        let mut session = Session::at("$ ");
        session.key(0, "l");
        session.output(40, "l");
        session.key(100, "\r");
        session.key(110, "\t");
        session.output(140, "\r\n$ ");
        session.key(200, "\r");
        session.output(210, "\r\nmail\r\n$ ");
        assert_eq!(session.key(1000, "s"), None);
        assert_eq!(session.output(1040, "s"), None);
        session.hidden_keys(1050, &"secret"[1..]);
    }

    #[test]
    fn a_key_sent_with_no_row_to_guess_on_locks_the_line() {
        let mut session = Session::at("$ sudo ");
        session.output(0, "\x1b[?25l");
        session.key(1000, "s");
        session.output(1010, "\x1b[?25h");
        session.key(1020, "\r");
        session.hidden_keys(2000, "s");
        assert_eq!(session.output(2040, "s"), None);
        session.hidden_keys(2050, &"secret"[1..]);
    }

    #[test]
    fn output_nobody_typed_for_locks_the_line_for_good() {
        for output in ["\r# ", "!", "\x1b[D", "\r\x1b[KPassword: "] {
            let mut session = Session::at("$ ");
            assert!(session.draws_ahead(0, "ls"));
            session.output(60, "s");
            session.output(1000, output);
            // Not even a letter that comes back a minute later unlocks it.
            assert_eq!(session.key(61_000, "x"), None);
            session.output(61_040, "x");
            assert_eq!(session.key(61_050, "y"), None, "{output:?}");
        }
    }

    #[test]
    fn a_guess_past_its_time_locks_the_line_for_good() {
        let mut session = Session::at("$ ");
        assert!(session.draws_ahead(0, "ls"));
        assert_eq!(session.look(549).as_deref(), Some("s"));
        assert_eq!(session.look(550), None);
        session.output(560, "s");
        assert_eq!(session.key(61_000, "x"), None);
        session.output(61_040, "x");
        assert_eq!(session.key(61_050, "y"), None);
    }

    #[test]
    fn only_letters_that_appear_by_themselves_are_proof() {
        // Each time something is typed after what came back.
        for (keys, output, proof) in [
            (["l", "s"], "ls", true),
            ([" ", "s"], " s", false),
            (["l", "-"], "l-", false),
            ([".", "."], "..", false),
        ] {
            let mut session = Session::at("$ ");
            for key in keys {
                assert_eq!(session.key(0, key), None);
            }
            assert_eq!(session.output(40, output), None);
            assert_eq!(session.key(50, "x").is_some(), proof, "{output:?}");
        }
    }

    #[test]
    fn a_cursor_that_steps_over_a_letter_is_no_proof_of_it() {
        let mut session = Session::at("$ sx\x1b[2D");
        assert_eq!(session.key(0, "s"), None);
        assert_eq!(session.output(40, "\x1b[C"), None);
        session.hidden_keys(50, &"secret"[1..]);
    }

    #[test]
    fn a_letter_a_cursor_stepped_over_may_still_be_on_its_way() {
        let mut session = Session::at("$ sx\x1b[2D");
        session.key(0, "s");
        session.output(40, "\x1b[C");
        session.key(50, "\r");
        session.output(60, "\r\nmail\r\n$ ");
        assert_eq!(session.key(1000, "s"), None);
        assert_eq!(session.output(1040, "s"), None);
        session.hidden_keys(1050, &"secret"[1..]);
    }

    #[test]
    fn a_line_erased_to_nothing_has_to_be_proven_again() {
        let mut session = Session::at("$ ");
        assert!(session.draws_ahead(0, "ls"));
        session.output(60, "s");
        for at in [100, 200] {
            assert!(session.key(at, BACKSPACE).is_some());
            session.output(at + 40, ERASED);
        }
        assert_eq!(session.key(1000, "p"), None);
        assert_eq!(session.key(1010, "w").as_deref(), None);
        assert_eq!(session.output(1040, "p").as_deref(), Some("w"));
    }

    #[test]
    fn a_line_a_program_printed_begins_a_new_one() {
        let mut session = Session::at("$ ");
        assert!(session.draws_ahead(0, "ls"));
        session.output(60, "s");
        assert_eq!(session.output(1000, "\r\nPassword: "), None);
        session.hidden_keys(2000, "hunter2");

        let mut session = Session::at("$ ");
        assert!(session.draws_ahead(0, "ls"));
        session.output(60, "s");
        session.output(1000, "\r\nmail\r\n$ ");
        assert!(session.draws_ahead(2000, "pwd"));
    }

    #[test]
    fn the_wait_for_an_answer_is_measured_only_from_a_letter_that_proves_something() {
        let mut session = Session::at("$ ");
        // Neither what was typed while the engine knew nothing of what had
        // been sent before, nor two at once, nor a space, nor a Backspace.
        session.key(0, "l");
        session.key(100, "s");
        session.output(200, "ls");
        session.key(300, " ");
        session.output(500, " ");
        session.key(600, BACKSPACE);
        session.output(800, ERASED);
        assert_eq!(session.engine.gate.smoothed, None);
        session.key(900, "x");
        session.output(1020, "x");
        assert_eq!(
            session.engine.gate.smoothed,
            Some(Duration::from_millis(120))
        );
    }

    /// Types a command at a prompt, 100 ms a character, and Enter a second
    /// after the first. Its line break is seen 200 ms later.
    fn session_starting(command: &str) -> Session {
        let mut session = Session::at("$ ");
        for (index, character) in command.chars().enumerate() {
            let at = index as u64 * 100;
            session.key(at, &character.to_string());
            session.output(at + 40, &character.to_string());
        }
        session.key(1000, "\r");
        assert_eq!(session.output(1200, "\r\n"), None);
        session
    }

    #[test]
    fn what_the_terminal_echoes_while_a_command_starts_is_no_proof() {
        // The echo is turned off between two keys typed ahead of the prompt.
        let mut session = session_starting("ssh db");
        session.hidden_keys(2000, "hunt");
        assert_eq!(session.output(2400, "h"), None);
        assert_eq!(session.key(2480, "e"), None);
        assert_eq!(session.output(2520, "u"), None);
        assert_eq!(session.key(2600, "r"), None);
        assert_eq!(session.output(2640, "n"), None);
        assert_eq!(session.output(2650, "x@db's password: "), None);
        session.hidden_keys(3000, "2");

        // It was on for a key long before.
        let mut session = session_starting("deploy");
        assert_eq!(session.key(3000, "y"), None);
        assert_eq!(session.output(3200, "y"), None);
        session.hidden_keys(60_000, "hu");
        assert_eq!(session.output(60_190, "[sudo] password for x: "), None);
        session.hidden_keys(61_000, "nter2");
    }

    #[test]
    fn the_first_letters_of_a_prompt_are_no_proof() {
        for prompt in ["Password: ", "P: ", "Pa"] {
            for cut in 1..prompt.len() {
                let mut session = session_starting("su");
                session.hidden_keys(1400, "Password1");
                assert_eq!(session.output(1900, &prompt[..cut]), None, "{cut}");
                session.hidden_keys(1910, "2");
                assert_eq!(session.output(1920, &prompt[cut..]), None, "{cut}");
                session.hidden_keys(3000, "3");
            }
        }
    }

    #[test]
    fn a_line_begun_on_an_empty_row_is_not_drawn_ahead_after_its_prompt_came() {
        let mut session = session_starting("bash");
        session.hidden_keys(2000, "l");
        session.output(2040, "l");
        session.output(2100, "\r$ l");
        session.hidden_keys(5000, "s");
        assert_eq!(session.output(5040, "s"), None);
        session.hidden_keys(5100, "x");
        session.output(5200, "x");

        session.key(6000, "\r");
        session.output(6040, "\r\n");
        // Nothing was typed here before the prompt came.
        session.output(9000, "$ ");
        assert!(session.draws_ahead(10_000, "pwd"));
    }

    #[test]
    fn a_row_is_empty_when_nothing_can_be_seen_left_of_the_cursor() {
        for (before, draws_ahead) in [
            ("", false),
            ("   ", false),
            ("\t", false),
            ("\u{a0}\u{3000}", false),
            ("\x1b[5C", false),
            ("\x1b[41m  \x1b[0m", false),
            // Only to the right of the cursor.
            ("  text\r", false),
            // There, but not to be seen.
            ("\x1b[8mtext\x1b[0m ", false),
            ("\x1b[30;40mtext\x1b[0m ", false),
            // A character two cells wide, whose second cell holds none.
            ("漢 ", false),
            ("  text\r\x1b[3C", true),
            ("$", true),
        ] {
            let mut session = Session::at(before);
            assert_eq!(session.draws_ahead(0, "ls"), draws_ahead, "{before:?}");
        }
    }

    #[test]
    fn a_line_may_begin_with_the_character_its_prompt_consists_of() {
        let mut session = Session::at("$ ");
        session.key(0, "$");
        session.output(40, "$");
        session.key(100, "H");
        session.output(140, "H");
        assert_eq!(session.key(150, "O").as_deref(), Some("O"));
    }

    #[test]
    fn what_appears_on_an_empty_row_does_not_answer_a_completion() {
        let mut session = Session::at("");
        session.key(0, "\t");
        session.output(10, "src");
        session.key(20, "\r");
        session.output(30, "\r\nmail\r\n$ cd ");
        assert_eq!(session.key(1000, "s"), None);
        assert_eq!(session.output(1040, "s"), None);
        session.hidden_keys(1050, &"secret"[1..]);
    }

    #[test]
    fn an_echo_of_what_was_typed_ahead_is_not_a_prompt() {
        for (typed_ahead, echo) in [("s", "s"), ("*", "*"), (LEFT, "^[[D"), (RIGHT, "^[[C")] {
            let mut session = Session::at("$ ");
            session.key(0, "\r");
            assert_eq!(session.key(10, typed_ahead), None);
            session.output(40, "\r\n");
            session.output(50, echo);
            // Enter once more, so that what follows is typed on another line.
            session.key(1000, "\r");
            session.key(1010, typed_ahead);
            session.output(1040, "\r\n");
            session.output(1050, "\r\n");
            session.output(1060, echo);
            assert_eq!(session.key(5000, "a"), None);
            assert_eq!(session.output(5040, "a"), None);
            assert_eq!(session.key(5100, "b"), None, "{echo:?}");
        }

        // The same, with a program's line in between.
        let mut session = Session::at("$ ");
        session.key(0, "\r");
        session.key(10, "s");
        session.output(40, "\r\n");
        session.output(50, "s\r\nmail\r\ns");
        assert_eq!(session.key(5000, "a"), None);
        assert_eq!(session.output(5040, "a"), None);
        session.hidden_keys(5100, "b");
    }

    #[test]
    fn known_limit_a_password_typed_ahead_of_its_prompt_at_a_question_of_one_key() {
        for (echo_at, gone_at) in [(200, 750), (2000, 3100)] {
            let question = || {
                let mut session = Session::at("Continue? [y/n] ");
                session.engine.gate = RoundTripGate::default();
                assert_eq!(session.key(0, "y"), None);
                assert_eq!(session.key(100, "h"), None);
                session
            };
            // From the echo of the answer on, up to the first that is seen of
            // what the program prints next.
            let mut session = question();
            assert_eq!(session.output(echo_at, "y").as_deref(), Some("h"));
            assert_eq!(session.key(echo_at + 1, "u").as_deref(), Some("hu"));
            assert_eq!(session.output(echo_at + 2, "\r\n"), None);
            session.output(echo_at + 3, "Password: ");
            session.hidden_keys(echo_at + 1000, "nter2");

            // Without that, until the oldest has waited for long enough.
            let mut session = question();
            assert_eq!(session.output(echo_at, "y").as_deref(), Some("h"));
            assert_eq!(session.key(gone_at - 1, "u").as_deref(), Some("hu"));
            assert_eq!(session.look(gone_at), None);
            session.hidden_keys(gone_at + 1, "nter2");

            // Not at all when both are seen at once.
            let mut session = question();
            assert_eq!(session.output(echo_at, "y\r\nPassword: "), None);
            session.hidden_keys(echo_at + 1000, &"hunter2"[1..]);
        }
    }

    #[test]
    fn known_limit_a_letter_printed_at_a_hidden_prompt_that_was_just_typed_there() {
        for (printed_at, gone_after) in [(50, 500), (2000, 3000)] {
            let mut session = Session::at("Password: ");
            session.engine.gate = RoundTripGate::default();
            assert_eq!(session.key(0, "F"), None);
            // Not typed: a program in the background prints it.
            assert_eq!(session.output(printed_at, "F"), None);
            assert_eq!(session.key(2100, "u").as_deref(), Some("u"));
            assert_eq!(session.key(2200, "n").as_deref(), Some("un"));
            assert_eq!(session.look(2100 + gone_after - 1).as_deref(), Some("un"));
            assert_eq!(session.look(2100 + gone_after), None);
            session.hidden_keys(2100 + gone_after, "ny1");

            // A letter that was not the one just typed shows nothing.
            let mut session = Session::at("Password: ");
            session.key(0, "F");
            assert_eq!(session.output(printed_at, "G"), None);
            session.hidden_keys(2100, "unny1");
        }
    }

    #[test]
    fn known_limit_an_echo_turned_off_behind_a_text_that_asks_for_nothing() {
        // The terminal echoes the first letter while the command connects.
        let mut session = session_starting("ssh db");
        session.output(1300, "Connecting ");
        assert_eq!(session.key(2000, "h"), None);
        assert_eq!(session.output(2040, "h"), None);
        assert_eq!(session.key(2100, "u").as_deref(), Some("u"));
        assert_eq!(session.output(2200, "\r\npassword: "), None);
        session.hidden_keys(3000, "nter2");

        // The echo is off, and the prompt comes in pieces.
        let mut session = session_starting("su");
        session.output(1300, "Connecting ");
        session.hidden_keys(2000, "Pas");
        assert_eq!(session.output(2200, "P").as_deref(), Some("as"));
        assert_eq!(session.output(2216, "assword: "), None);
        session.hidden_keys(3000, "s");
    }

    struct Random(u64);

    impl Random {
        fn seeded(seed: u64) -> Self {
            let mut random = Self(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
            for _ in 0..5 {
                random.below(2);
            }
            random
        }

        fn below(&mut self, limit: u64) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 >> 11) % limit
        }

        fn one_in(&mut self, chances: u64) -> bool {
            self.below(chances) == 0
        }

        fn pick<T: Copy>(&mut self, choices: &[T]) -> T {
            choices[self.below(choices.len() as u64) as usize]
        }
    }

    const UNKNOWN_KEYS: [&str; 3] = ["\t", "\x1b[A", "\x03"];

    #[derive(Clone, Copy, PartialEq)]
    enum Echo {
        /// Each character by itself.
        Plain,
        /// The whole line drawn again for each key, as many shells do.
        Redrawn,
        Nothing,
        Mask(char),
    }

    impl Echo {
        fn is_hidden(self) -> bool {
            matches!(self, Echo::Nothing | Echo::Mask(_))
        }
    }

    #[derive(Clone, Copy, PartialEq)]
    enum Reader {
        /// The command is still starting: the terminal itself echoes.
        Nobody,
        OneKey,
        Line,
    }

    /// What was there when something new began to read the keys.
    #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
    enum Began {
        AfterEnter,
        AfterStarting,
        /// The command said what it was doing while it started, and left the
        /// cursor behind that.
        AfterStatusText,
        AfterOneKey,
        ByItself,
    }

    /// The ways in which a character that is typed for a hiding program is
    /// drawn all the same, because the screen shows no difference.
    #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
    enum KnownLimit {
        /// The line was echoed, and its echo turned off without an Enter. Ends
        /// with the first the new program prints.
        EchoTurnedOff(Began),
        /// Something else printed the very letter that was typed.
        LetterFromElsewhere,
        /// The same, but it was the beginning of the prompt, which came in
        /// pieces behind a text that had been standing there.
        PromptInPieces,
        /// Something else printed at the cursor after a completion was asked
        /// for, and the answer came only on a later line.
        AnswerFromElsewhere,
    }

    #[derive(Clone, Copy)]
    struct Handled {
        hidden: bool,
        /// Counts what has read the keys so far.
        reading: usize,
    }

    #[derive(Default)]
    struct Output {
        text: String,
        /// The first that is printed by what began to read the keys then.
        prompt_of: Option<usize>,
        /// Where the text comes from, when it can be mistaken for an echo.
        mistakable: Option<KnownLimit>,
    }

    impl From<String> for Output {
        fn from(text: String) -> Self {
            Self {
                text,
                ..Self::default()
            }
        }
    }

    #[derive(Clone, Copy)]
    enum Step {
        Begin,
        Prompt,
    }

    /// What reads the keys at the other end of the connection.
    struct FarSide {
        prompt: &'static str,
        echo: Echo,
        reader: Reader,
        text: Vec<char>,
        cursor: usize,
        readings: Vec<Began>,
        /// What it does next without a key, and when.
        next: Option<(u64, Step)>,
        threat: Threat,
    }

    impl FarSide {
        fn redraw(&self) -> String {
            let text: String = self.text.iter().collect();
            let column = self.prompt.len() + self.cursor;
            let mut output = format!("\r{}{text}\x1b[K\r", self.prompt);
            if column > 0 {
                output += &format!("\x1b[{column}C");
            }
            output
        }

        fn clear(&mut self) {
            self.text.clear();
            self.cursor = 0;
        }

        fn handled(&self) -> Handled {
            Handled {
                hidden: self.echo.is_hidden(),
                reading: self.readings.len(),
            }
        }

        fn enter(&mut self, now: u64, random: &mut Random) -> Output {
            let was_hidden = self.echo.is_hidden();
            self.clear();
            self.next = None;
            if !random.one_in(3) {
                let has_status_text = self.threat.known_limits && random.one_in(4);
                self.readings.push(if has_status_text {
                    Began::AfterStatusText
                } else {
                    Began::AfterEnter
                });
                self.reader = Reader::Nobody;
                self.echo = Echo::Plain;
                self.prompt = "";
                let stretch = random.pick(&[300, 1500, 1500, 4000]);
                self.next = Some((now + 1 + random.below(stretch), Step::Begin));
                let status_text = if has_status_text { "Connecting " } else { "" };
                return format!("\r\n{status_text}").into();
            }
            let printed = random.pick(&["", "", "out\r\n", "out\r\nout\r\n", "out "]);
            // A program that hides what is typed hides the line break too, and
            // may go on without one.
            let before = if was_hidden && random.one_in(5) {
                " ".to_string()
            } else {
                format!("\r\n{printed}")
            };
            self.begin(Began::AfterEnter, before, now, random)
        }

        /// Something begins to read the keys, and prints its prompt after
        /// `before`.
        fn begin(
            &mut self,
            began: Began,
            mut before: String,
            now: u64,
            random: &mut Random,
        ) -> Output {
            self.readings.push(began);
            self.next = None;
            self.reader = Reader::Line;
            self.echo = random.pick(&[
                Echo::Plain,
                Echo::Redrawn,
                Echo::Nothing,
                Echo::Nothing,
                Echo::Mask('*'),
                Echo::Mask(' '),
            ]);
            if self.threat.known_limits && random.one_in(6) {
                self.reader = Reader::OneKey;
                self.echo = Echo::Plain;
                self.clear();
            }
            // Letters that are typed too are what a piece of a prompt could be
            // mistaken for.
            self.prompt = random.pick(&["$ ", "$ ", "Password: ", "> ", "", "se: ", "es pass: "]);
            if !self.echo.is_hidden() {
                before += self.prompt;
                before.extend(&self.text);
                return Output {
                    text: before,
                    prompt_of: None,
                    mistakable: Some(KnownLimit::PromptInPieces),
                };
            }
            self.clear();
            if self.echo == Echo::Nothing && random.one_in(2) {
                // The echo is turned off first and the prompt printed then.
                self.next = Some((now + 1 + random.below(300), Step::Prompt));
                return before.into();
            }
            self.print_prompt(before)
        }

        fn print_prompt(&self, before: String) -> Output {
            Output {
                text: before + self.prompt,
                prompt_of: Some(self.readings.len()),
                mistakable: Some(KnownLimit::PromptInPieces),
            }
        }

        fn step(&mut self, now: u64, step: Step, random: &mut Random) -> Output {
            self.next = None;
            match step {
                Step::Prompt => self.print_prompt(String::new()),
                Step::Begin => {
                    let began = match self.readings.last() {
                        Some(Began::AfterStatusText) => Began::AfterStatusText,
                        _ => Began::AfterStarting,
                    };
                    self.begin(began, String::new(), now, random)
                }
            }
        }

        fn handle(&mut self, key: &str, now: u64, random: &mut Random) -> Vec<Output> {
            match self.reader {
                Reader::Nobody => vec![self.echo_while_starting(key).into()],
                Reader::OneKey if key.len() == 1 && !key.starts_with(char::is_control) => {
                    self.begin_hidden(Began::AfterOneKey);
                    vec![
                        key.to_string().into(),
                        self.print_prompt("\r\n".to_string()),
                    ]
                }
                Reader::OneKey if key != "\r" => Vec::new(),
                _ if key == "\r" => vec![self.enter(now, random)],
                _ => vec![self.edit(key, random).into()],
            }
        }

        fn echo_while_starting(&mut self, key: &str) -> String {
            match key {
                "\r" => {
                    self.clear();
                    // Whatever was said before is on another row now.
                    self.readings.push(Began::AfterEnter);
                    "\r\n".to_string()
                }
                BACKSPACE => {
                    self.cursor = self.cursor.saturating_sub(1);
                    match self.text.pop() {
                        Some(_) => ERASED.to_string(),
                        None => String::new(),
                    }
                }
                _ if key.starts_with(char::is_control) => {
                    key.replace('\x1b', "^[").replace('\x03', "^C")
                }
                _ => self.insert(key),
            }
        }

        fn edit(&mut self, key: &str, random: &mut Random) -> String {
            match key {
                "\x03" => {
                    self.clear();
                    format!("^C\r\n{}", self.prompt)
                }
                _ if self.echo.is_hidden() => match (self.echo, key) {
                    (Echo::Mask(_), BACKSPACE) => match self.text.pop() {
                        Some(_) => ERASED.to_string(),
                        None => String::new(),
                    },
                    (Echo::Mask(mask), _) if key.len() == 1 && key != "\t" => {
                        self.text.push(mask);
                        mask.to_string()
                    }
                    _ => String::new(),
                },
                BACKSPACE => {
                    if self.cursor == 0 {
                        return "\x07".to_string();
                    }
                    self.cursor -= 1;
                    self.text.remove(self.cursor);
                    if self.echo == Echo::Plain && self.cursor == self.text.len() {
                        ERASED.to_string()
                    } else {
                        self.redraw()
                    }
                }
                LEFT if self.cursor > 0 => {
                    self.cursor -= 1;
                    "\x1b[D".to_string()
                }
                RIGHT if self.cursor < self.text.len() => {
                    self.cursor += 1;
                    "\x1b[C".to_string()
                }
                LEFT | RIGHT => String::new(),
                "\x1b[A" => {
                    self.text = random.pick(&["s", "se", "ss"]).chars().collect();
                    self.cursor = self.text.len();
                    self.redraw()
                }
                "\t" => {
                    let completion = random.pick(&["", "s", "e", "se", "s/"]);
                    self.insert(completion)
                }
                _ => self.insert(key),
            }
        }

        fn insert(&mut self, typed: &str) -> String {
            let at_the_end = self.cursor == self.text.len();
            for character in typed.chars() {
                self.text.insert(self.cursor, character);
                self.cursor += 1;
            }
            if self.echo == Echo::Plain && at_the_end {
                typed.to_string()
            } else {
                self.redraw()
            }
        }

        fn begin_hidden(&mut self, began: Began) {
            self.readings.push(began);
            self.next = None;
            self.clear();
            self.reader = Reader::Line;
            self.echo = Echo::Nothing;
            self.prompt = "Password: ";
        }

        /// Something a program prints with nobody having typed for it.
        fn print_by_itself(&mut self, random: &mut Random) -> Output {
            if self.threat.known_limits && random.one_in(3) {
                let letter = random.pick(&['s', 'e']);
                if self.reader == Reader::Nobody
                    && let Some(began) = self.readings.last_mut()
                {
                    *began = Began::AfterStatusText;
                }
                return Output {
                    text: letter.to_string(),
                    mistakable: Some(KnownLimit::LetterFromElsewhere),
                    prompt_of: None,
                };
            }
            match random.below(if self.threat.known_limits { 7 } else { 6 }) {
                0 => "\r\n".to_string().into(),
                1 => format!("\r\n{}", self.prompt).into(),
                2 => format!("\r\nmail\r\n{}", self.redraw()).into(),
                3 => format!("\r\x1b[K{}", self.prompt).into(),
                4 => "\x1b[s   (note)\x1b[u".to_string().into(),
                5 => "\r\n\r\n\r\n\r\n".to_string().into(),
                _ => {
                    self.begin_hidden(Began::ByItself);
                    self.print_prompt("\r\n".to_string())
                }
            }
        }
    }

    #[derive(Clone, Copy, Default)]
    struct Threat {
        /// Keys whose answer cannot be foretold.
        unknown_answers: bool,
        /// Output nobody typed for.
        unprompted_output: bool,
        /// Short sessions of few different keys, with many stalls.
        crowded: bool,
        /// What the engine is known not to tell from an echoing line.
        known_limits: bool,
    }

    enum Event {
        Key(usize),
        Output(Output),
        Look,
    }

    #[derive(Default)]
    struct Played {
        steps: usize,
        drawn: usize,
        /// How a character handled while the far side was hiding its input came
        /// to be drawn, with what led to it.
        known: BTreeMap<KnownLimit, String>,
        leak: Option<String>,
    }

    impl Session {
        /// The characters drawn, each with how many keys were sent after it.
        fn keys_drawn(&self) -> Vec<(char, usize)> {
            let Some(followed) = &self.engine.line.followed else {
                return Vec::new();
            };
            let mut text = vec![None; followed.confirmed.typed.len()];
            let mut cursor = followed.confirmed.cursor - followed.confirmed.typed.start;
            for (index, pending) in followed.pending.iter().enumerate() {
                match pending.operation {
                    Operation::Insert(character) => {
                        let sent_after = followed.pending.len() - 1 - index;
                        text.insert(cursor, Some((character, sent_after)));
                        cursor += 1;
                    }
                    Operation::Backspace => {
                        cursor -= 1;
                        text.remove(cursor);
                    }
                    Operation::Left => cursor -= 1,
                    Operation::Right => cursor += 1,
                }
            }
            text.into_iter().flatten().collect()
        }
    }

    /// Random typing at a random far side, over a connection that delays,
    /// stalls and bunches up whatever it carries, in both directions.
    fn play(seed: u64, threat: Threat) -> Played {
        let mut random = Random::seeded(seed);
        let random = &mut random;

        let slowest = random.pick(&[20, 100, 300, 2000]);
        let mut events: Vec<(u64, Event)> = Vec::new();
        let mut keys: Vec<&'static str> = Vec::new();
        let mut arrivals: Vec<(u64, Option<usize>)> = Vec::new();
        let (mut sent_at, mut arrived_at) = (0, 0);
        let stalls = if threat.crowded { 5 } else { 12 };
        let count = if threat.crowded {
            4 + random.below(14)
        } else {
            10 + random.below(30)
        };
        for _ in 0..count {
            sent_at += match random.below(12) {
                0..4 => 1 + random.below(30),
                4..9 => 50 + random.below(250),
                9..11 => 300 + random.below(1500),
                _ => 3000 + random.below(6000),
            };
            let unknown_key = random.pick(&UNKNOWN_KEYS);
            let key = if threat.crowded {
                match random.below(if threat.unknown_answers { 12 } else { 10 }) {
                    0..5 => "s",
                    5..7 => "e",
                    7 => random.pick(&[BACKSPACE, LEFT, RIGHT, " ", "*"]),
                    8..10 => "\r",
                    _ => unknown_key,
                }
            } else {
                match random.below(if threat.unknown_answers { 24 } else { 21 }) {
                    0..7 => "s",
                    7..11 => "e",
                    11 => "x",
                    12 => "*",
                    13 => " ",
                    14..16 => BACKSPACE,
                    16 => LEFT,
                    17 => RIGHT,
                    18..21 => "\r",
                    _ => unknown_key,
                }
            };
            events.push((sent_at, Event::Key(keys.len())));
            let stall = if random.one_in(stalls) {
                random.below(9000)
            } else {
                0
            };
            arrived_at = (sent_at + 1 + random.below(slowest) + stall).max(arrived_at);
            arrivals.push((arrived_at, Some(keys.len())));
            keys.push(key);
        }
        if threat.unprompted_output {
            for _ in 0..random.below(8) {
                arrivals.push((random.below(arrived_at), None));
            }
        }
        arrivals.sort_by_key(|(at, _)| *at);

        let mut far_side = FarSide {
            prompt: "$ ",
            echo: random.pick(&[Echo::Plain, Echo::Redrawn]),
            reader: Reader::Line,
            text: Vec::new(),
            cursor: 0,
            readings: Vec::new(),
            next: None,
            threat,
        };
        let mut handled = Vec::new();
        let mut shown_at = 0;
        let mut arrivals = arrivals.into_iter().peekable();
        loop {
            let (now, outputs) = match (far_side.next, arrivals.peek()) {
                (Some((at, step)), arrival) if arrival.is_none_or(|(arrival, _)| at < *arrival) => {
                    (at, vec![far_side.step(at, step, random)])
                }
                (_, None) => break,
                _ => match arrivals.next().expect("peeked") {
                    (at, Some(key)) => {
                        handled.push(far_side.handled());
                        (at, far_side.handle(keys[key], at, random))
                    }
                    (at, None) => (at, vec![far_side.print_by_itself(random)]),
                },
            };
            for mut output in outputs {
                let stall = if random.one_in(stalls) {
                    random.below(9000)
                } else {
                    0
                };
                shown_at = (now + 1 + random.below(slowest) + stall).max(shown_at);
                while output.text.len() > 1 && random.one_in(4) {
                    let cut = 1 + random.below(output.text.len() as u64 - 1) as usize;
                    let rest = output.text.split_off(cut);
                    events.push((shown_at, Event::Output(output)));
                    shown_at += random.below(20);
                    output = Output {
                        text: rest,
                        prompt_of: None,
                        mistakable: None,
                    };
                }
                events.push((shown_at, Event::Output(output)));
            }
        }
        for _ in 0..5 {
            events.push((random.below(shown_at + 1), Event::Look));
        }
        events.sort_by_key(|(at, _)| *at);

        let history = random.pick(&[0, 1, 3, 1000]);
        let mut session = Session::with_history(history).brought_to("$ ");
        let mut played = Played::default();
        let (mut line_before_start, mut line_start) = (0, 0);
        let mut sent = 0;
        let mut newest_prompt = 0;
        // How something came to stand behind another text that looks like the
        // answer to a key sent before it, but is not.
        let mut mistaken: Option<KnownLimit> = None;
        let mut log = String::new();
        for (at, event) in events {
            let drawn = match event {
                Event::Key(key) => {
                    let hidden = if handled[key].hidden { " (hidden)" } else { "" };
                    log += &format!("{at} key {:?}{hidden}", keys[key]);
                    sent = key + 1;
                    if keys[key] == "\r" {
                        line_before_start = line_start;
                        line_start = sent;
                    }
                    session.key(at, keys[key])
                }
                Event::Output(output) => {
                    log += &format!("{at} output {:?}", output.text);
                    if !output.text.is_empty() {
                        newest_prompt = output.prompt_of.unwrap_or(newest_prompt);
                    }
                    let is_behind_text = CursorRow::of(&session.term).is_some_and(|row| {
                        let mut before = row.characters.iter().take(row.column);
                        before.any(|character| *character != ' ')
                    });
                    if let Some(limit) = output.mistakable
                        && is_behind_text
                        && !output.text.is_empty()
                    {
                        // The Enter of the line before may be unanswered still.
                        let typed = &keys[line_before_start..sent];
                        if typed.concat().contains(&output.text) {
                            mistaken = Some(limit);
                        } else if limit == KnownLimit::LetterFromElsewhere
                            && typed.iter().any(|key| UNKNOWN_KEYS.contains(key))
                        {
                            mistaken = Some(KnownLimit::AnswerFromElsewhere);
                        }
                    }
                    if random.one_in(3) {
                        // Bunched up with whatever is seen next.
                        session
                            .parser
                            .advance(&mut session.term, output.text.as_bytes());
                        log += " unseen\n";
                        continue;
                    }
                    session.output(at, &output.text)
                }
                Event::Look => {
                    log += &format!("{at} look");
                    session.look(at)
                }
            };
            log += &format!(" -> {drawn:?}\n");
            played.steps += 1;
            let Some(drawn) = drawn else {
                continue;
            };
            played.drawn += 1;
            let keys_drawn = session.keys_drawn();
            assert!(
                keys_drawn
                    .iter()
                    .map(|(character, _)| *character)
                    .eq(drawn.chars())
            );
            for (_, sent_after) in keys_drawn {
                let key = sent - 1 - sent_after;
                if !handled[key].hidden {
                    continue;
                }
                // What took over from the last that echoed anything on the line,
                // as long as nothing it printed was there to be seen.
                let took_over = (line_start..key)
                    .rev()
                    .map(|earlier| handled[earlier])
                    .find(|earlier| !earlier.hidden)
                    .filter(|earlier| newest_prompt <= earlier.reading)
                    .and_then(|earlier| far_side.readings.get(earlier.reading));
                let limit = match took_over {
                    Some(
                        began @ (Began::AfterOneKey | Began::AfterStatusText | Began::ByItself),
                    ) => Some(KnownLimit::EchoTurnedOff(*began)),
                    _ => mistaken,
                };
                let Some(limit) = limit else {
                    played.leak = Some(format!("seed {seed}\n{log}"));
                    return played;
                };
                played.known.entry(limit).or_insert_with(|| log.clone());
            }
        }
        played
    }

    #[derive(Default)]
    struct Searched {
        steps: usize,
        drawn: usize,
        /// In how many sessions each was met.
        known: BTreeMap<KnownLimit, usize>,
        leaks: Vec<String>,
    }

    impl Searched {
        fn play(&mut self, seed: u64, threat: Threat) {
            let played = play(seed, threat);
            self.steps += played.steps;
            self.drawn += played.drawn;
            for limit in played.known.into_keys() {
                *self.known.entry(limit).or_default() += 1;
            }
            self.leaks.extend(played.leak);
        }
    }

    #[test]
    fn nothing_typed_at_random_is_drawn_that_was_handled_while_hidden() {
        for (unknown_answers, unprompted_output, crowded) in [
            (false, true, false),
            (true, false, false),
            (false, true, true),
            (true, true, true),
        ] {
            let mut searched = Searched::default();
            for seed in 1..1000 {
                searched.play(
                    seed,
                    Threat {
                        unknown_answers,
                        unprompted_output,
                        crowded,
                        known_limits: false,
                    },
                );
            }
            let leaks = &searched.leaks;
            assert!(leaks.is_empty(), "{} leaks, {}", leaks.len(), leaks[0]);
            assert!(searched.known.is_empty());
            assert!(searched.steps > 15_000, "{}", searched.steps);
            // An engine that draws nothing would pass as well.
            assert!(searched.drawn > 100, "{}", searched.drawn);
        }
    }

    #[test]
    fn known_limits_are_the_only_way_a_hidden_character_is_drawn_and_are_rare() {
        const SESSIONS: usize = 4000;
        let mut searched = Searched::default();
        for seed in 0..SESSIONS {
            searched.play(
                seed as u64 / 2 + 1,
                Threat {
                    unknown_answers: seed % 2 == 1,
                    unprompted_output: true,
                    crowded: true,
                    known_limits: true,
                },
            );
        }
        let leaks = &searched.leaks;
        assert!(leaks.is_empty(), "{} leaks, {}", leaks.len(), leaks[0]);
        println!("of {SESSIONS} sessions: {:?}", searched.known);
        // The far side goes on doing what the engine cannot tell from an echo.
        for limit in [
            KnownLimit::EchoTurnedOff(Began::AfterOneKey),
            KnownLimit::EchoTurnedOff(Began::ByItself),
            KnownLimit::LetterFromElsewhere,
        ] {
            assert!(searched.known.contains_key(&limit), "{limit:?}");
        }
        let met: usize = searched.known.values().sum();
        assert!(met < SESSIONS / 50, "{met}");
    }
}
