//! The end of an agent's output, kept so that a tab opened later can draw what
//! it missed.

use std::collections::{BTreeMap, VecDeque};

use crate::protocol::Size;

/// Some thousands of lines of a busy TUI.
pub(crate) const MAX_BYTES: usize = 2 * 1024 * 1024;

/// Changes of size that are kept. Each is a reflow of everything drawn so far
/// when the output is replayed, and dragging a window's edge makes hundreds.
pub(crate) const MAX_SIZES: usize = 32;

#[derive(Default)]
pub(crate) struct Replay {
    bytes: VecDeque<u8>,
    dropped: Dropped,
    /// The size of the screen from each place in `bytes` on.
    sizes: VecDeque<(usize, Size)>,
    is_cut: bool,
}

impl Replay {
    pub(crate) fn push(&mut self, output: &[u8]) {
        self.push_within(output, MAX_BYTES);
    }

    fn push_within(&mut self, output: &[u8], limit: usize) {
        self.bytes.extend(output);
        if self.bytes.len() <= limit {
            return;
        }
        // Down to three quarters, so that this is not done on every write, and
        // then to a line's end, so that no escape sequence is cut in half.
        let mut drop = self.bytes.len() - limit * 3 / 4;
        if let Some(newline) = self.bytes.iter().skip(drop).position(|byte| *byte == b'\n') {
            drop += newline + 1;
        }
        let dropped: Vec<u8> = self.bytes.drain(..drop).collect();
        self.dropped.note(&dropped);
        self.is_cut = true;
        for (offset, _) in &mut self.sizes {
            *offset = offset.saturating_sub(drop);
        }
        while self.sizes.get(1).is_some_and(|(offset, _)| *offset == 0) {
            self.sizes.pop_front();
        }
    }

    pub(crate) fn resized(&mut self, size: Size) {
        if self.sizes.back().is_some_and(|(_, last)| *last == size) {
            return;
        }
        let here = self.bytes.len();
        // Nothing was drawn at the last one.
        if self.sizes.back().is_some_and(|(offset, _)| *offset == here) {
            self.sizes.pop_back();
        }
        self.sizes.push_back((here, size));
        if self.sizes.len() > MAX_SIZES {
            self.sizes.pop_front();
            if let Some((offset, _)) = self.sizes.front_mut() {
                *offset = 0;
            }
        }
    }

    pub(crate) fn size(&self) -> Option<Size> {
        self.sizes.back().map(|(_, size)| *size)
    }

    pub(crate) fn is_cut(&self) -> bool {
        self.is_cut
    }

    pub(crate) fn snapshot(&self) -> Vec<u8> {
        let mut snapshot = Vec::with_capacity(self.bytes.len() + 64);
        self.dropped.write(&mut snapshot);
        let (front, back) = self.bytes.as_slices();
        snapshot.extend_from_slice(front);
        snapshot.extend_from_slice(back);
        snapshot
    }

    /// The snapshot in pieces, each with the size its lines were wrapped at.
    pub(crate) fn snapshot_by_size(&self) -> Vec<(Size, Vec<u8>)> {
        let ends = self
            .sizes
            .iter()
            .skip(1)
            .map(|(offset, _)| *offset)
            .chain([self.bytes.len()]);
        let mut pieces: Vec<(Size, Vec<u8>)> = self
            .sizes
            .iter()
            .zip(ends)
            .map(|((start, size), end)| (*size, self.bytes.range(*start..end).copied().collect()))
            .collect();
        if let Some((_, first)) = pieces.first_mut() {
            let mut state = Vec::new();
            self.dropped.write(&mut state);
            first.splice(..0, state);
        }
        pieces
    }
}

/// What output that has been dropped left the terminal in: the alternate
/// screen, mouse reporting, the title. Without it what is left would be drawn,
/// and typed at, wrongly.
#[derive(Default)]
struct Dropped {
    modes: BTreeMap<String, bool>,
    title: Vec<u8>,
    application_keypad: bool,
    cursor_style: Vec<u8>,
    /// The kitty keyboard flags asked for, on the main and on the alternate
    /// screen, each of which has its own.
    keyboard: [Vec<u8>; 2],
    /// The colours in force, as the sequences that set them.
    colors: Vec<u8>,
}

/// Longer ones are not what anyone set by hand.
const MAX_TITLE_BYTES: usize = 1024;
const MAX_COLOR_BYTES: usize = 256;
const MAX_KEYBOARD_DEPTH: usize = 16;
/// Programs set a dozen or so. The rest of any more are made up.
const MAX_MODES: usize = 64;
/// The private modes a terminal acts on.
const ACTED_ON_MODES: &[u16] = &[
    1, 3, 6, 7, 12, 25, 47, 1000, 1001, 1002, 1003, 1004, 1005, 1006, 1007, 1042, 1047, 1049, 2004,
];

impl Dropped {
    fn note(&mut self, output: &[u8]) {
        let mut rest = output;
        while let Some(start) = rest.iter().position(|byte| *byte == 0x1b) {
            rest = &rest[start + 1..];
            match rest.first() {
                Some(b'[') => {
                    let Some(length) = rest[1..]
                        .iter()
                        .position(|byte| (0x40..0x7f).contains(byte))
                    else {
                        return;
                    };
                    self.note_control(&rest[1..1 + length], rest[1 + length]);
                    rest = &rest[length + 2..];
                }
                Some(b']') => {
                    let Some(length) = rest.iter().position(|byte| matches!(byte, 0x07 | 0x1b))
                    else {
                        return;
                    };
                    let command = &rest[1..length];
                    if let Some(title) = command
                        .strip_prefix(b"0;")
                        .or_else(|| command.strip_prefix(b"2;"))
                        && title.len() <= MAX_TITLE_BYTES
                    {
                        self.title = title.to_vec();
                    }
                    rest = &rest[length..];
                }
                Some(b'=') => self.application_keypad = true,
                Some(b'>') => self.application_keypad = false,
                Some(b'c') => *self = Self::default(),
                _ => {}
            }
        }
    }

    fn note_control(&mut self, parameters: &[u8], end: u8) {
        let text = String::from_utf8_lossy(parameters);
        match (parameters.first(), end) {
            (Some(b'?'), b'h' | b'l') => {
                for mode in text[1..].split(';') {
                    // `parse` alone would take a sign.
                    if mode.bytes().all(|byte| byte.is_ascii_digit())
                        && let Ok(mode) = mode.parse::<u16>()
                        // Synchronized output lasts one frame. Replaying its
                        // start with the end already in the output would only
                        // hold the drawing back.
                        && mode != 2026
                    {
                        self.note_mode(mode, end == b'h');
                    }
                }
            }
            (Some(b'>' | b'<' | b'='), b'u') => {
                let mut numbers = text[1..].split(';').map(|number| number.parse::<u8>().ok());
                let first = numbers.next().flatten();
                let second = numbers.next().flatten();
                let screen = usize::from(self.on_alternate_screen());
                let flags = &mut self.keyboard[screen];
                match parameters[0] {
                    b'>' => {
                        flags.push(first.unwrap_or(0));
                        if flags.len() > MAX_KEYBOARD_DEPTH {
                            flags.remove(0);
                        }
                    }
                    b'<' => {
                        let left = flags.len().saturating_sub(usize::from(first.unwrap_or(1)));
                        flags.truncate(left);
                    }
                    _ => {
                        let old = flags.pop().unwrap_or(0);
                        let given = first.unwrap_or(0);
                        flags.push(match second {
                            Some(2) => old | given,
                            Some(3) => old & !given,
                            _ => given,
                        });
                    }
                }
            }
            (_, b'q') if parameters.last() == Some(&b' ') => {
                self.cursor_style = parameters.to_vec();
            }
            (first, b'm') if first.is_none_or(|byte| byte.is_ascii_digit()) => {
                if first.is_none() || text == "0" || text.starts_with("0;") {
                    self.colors.clear();
                }
                if first.is_some() && text != "0" && self.colors.len() < MAX_COLOR_BYTES {
                    self.colors.extend_from_slice(b"\x1b[");
                    self.colors.extend_from_slice(parameters);
                    self.colors.push(b'm');
                }
            }
            _ => {}
        }
    }

    fn note_mode(&mut self, mode: u16, on: bool) {
        let mode = mode.to_string();
        if self.modes.len() >= MAX_MODES && !self.modes.contains_key(&mode) {
            // One no terminal acts on goes, whichever comes first: it draws
            // nothing, and so no number of made-up modes can push out one that
            // the replay is wrong without.
            let ignored = self.modes.keys().find(|kept| {
                kept.parse::<u16>()
                    .is_ok_and(|kept| !ACTED_ON_MODES.contains(&kept))
            });
            if let Some(ignored) = ignored.cloned() {
                self.modes.remove(&ignored);
            }
        }
        self.modes.insert(mode, on);
    }

    fn on_alternate_screen(&self) -> bool {
        ["1049", "1047", "47"]
            .iter()
            .any(|mode| self.modes.get(*mode) == Some(&true))
    }

    fn write(&self, to: &mut Vec<u8>) {
        let [main, alternate] = &self.keyboard;
        let push_keyboard = |flags: &[u8], to: &mut Vec<u8>| {
            for flags in flags {
                to.extend_from_slice(format!("\x1b[>{flags}u").as_bytes());
            }
        };
        push_keyboard(main, to);
        for (mode, on) in &self.modes {
            to.extend_from_slice(b"\x1b[?");
            to.extend_from_slice(mode.as_bytes());
            to.push(if *on { b'h' } else { b'l' });
        }
        if self.on_alternate_screen() {
            push_keyboard(alternate, to);
        }
        if self.application_keypad {
            to.extend_from_slice(b"\x1b=");
        }
        if !self.cursor_style.is_empty() {
            to.extend_from_slice(b"\x1b[");
            to.extend_from_slice(&self.cursor_style);
            to.push(b'q');
        }
        if !self.title.is_empty() {
            to.extend_from_slice(b"\x1b]2;");
            to.extend_from_slice(&self.title);
            to.push(0x07);
        }
        to.extend_from_slice(&self.colors);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn everything_is_replayed_while_it_fits() {
        let mut replay = Replay::default();
        replay.push(b"one\r\n");
        replay.push(b"two");
        assert_eq!(replay.snapshot(), b"one\r\ntwo");
    }

    #[test]
    fn a_long_history_is_cut_at_a_line_and_keeps_its_modes() {
        let mut replay = Replay::default();
        replay.push_within(b"\x1b[?1049h\x1b[?2004;1006h\x1b[?25l\x1b[?2026h\r\n", 100);
        for index in 0..40 {
            replay.push_within(
                format!("\x1b[32mline {index:02}\x1b[0m\r\n").as_bytes(),
                100,
            );
        }
        let snapshot = String::from_utf8(replay.snapshot()).unwrap();
        let lines = snapshot
            .strip_prefix("\x1b[?1006h\x1b[?1049h\x1b[?2004h\x1b[?25l")
            .unwrap_or_else(|| panic!("{snapshot:?}"));
        assert!(lines.starts_with("\x1b[32mline"), "{lines:?}");
        assert!(lines.ends_with("line 39\x1b[0m\r\n"));
        assert!(lines.len() <= 100);
    }

    #[test]
    fn a_mode_turned_off_again_stays_off() {
        let mut dropped = Dropped::default();
        dropped.note(b"\x1b[?1049hx\x1b[?1049l\x1b[?");
        assert_eq!(
            dropped.modes.into_iter().collect::<Vec<_>>(),
            [("1049".to_string(), false)]
        );
    }

    #[test]
    fn only_a_mode_that_is_a_sixteen_bit_number_is_kept() {
        let mut dropped = Dropped::default();
        dropped.note(
            b"\x1b[?65536h\x1b[?99999999999999999999h\x1b[?+7h\x1b[?65535h\x1b[?0001h\x1b[?02026h",
        );
        assert_eq!(
            dropped.modes.into_iter().collect::<Vec<_>>(),
            [("1".to_string(), true), ("65535".to_string(), true)]
        );
    }

    #[test]
    fn however_many_modes_are_set_few_are_kept_and_the_real_ones_stay() {
        const REAL: &[u8] =
            b"\x1b[?1h\x1b[?25l\x1b[?1000;1001;1002;1003;1004;1005;1006h\x1b[?1049h\x1b[?2004h";
        let written = |dropped: &Dropped| {
            let mut state = Vec::new();
            dropped.write(&mut state);
            String::from_utf8(state).unwrap()
        };
        let flood: String = (3000..13000).map(|mode| format!("\x1b[?{mode}h")).collect();

        let mut alone = Dropped::default();
        alone.note(REAL);
        let real = written(&alone);

        for output in [[REAL, flood.as_bytes()], [flood.as_bytes(), REAL]] {
            let mut dropped = Dropped::default();
            dropped.note(&output.concat());
            assert_eq!(dropped.modes.len(), MAX_MODES);
            for (mode, on) in &alone.modes {
                assert_eq!(dropped.modes.get(mode), Some(on), "?{mode}");
            }
            assert!(written(&dropped).len() < real.len() + MAX_MODES * "\x1b[?65535h".len());
        }
    }

    #[test]
    fn what_was_dropped_leaves_its_title_keyboard_and_colours() {
        let written = |output: &[u8]| {
            let mut dropped = Dropped::default();
            dropped.note(output);
            let mut state = Vec::new();
            dropped.write(&mut state);
            String::from_utf8(state).unwrap()
        };
        assert_eq!(
            written(b"\x1b]0;one\x07\x1b]2;two\x1b\\\x1b]8;;http://x\x1b\\"),
            "\x1b]2;two\x07"
        );
        assert_eq!(written(b"\x1b[>1u\x1b[>5u\x1b[<u\x1b[=2;2u"), "\x1b[>3u");
        // The alternate screen's are its own, and gone with it.
        assert_eq!(
            written(b"\x1b[>1u\x1b[?1049h\x1b[>7u"),
            "\x1b[>1u\x1b[?1049h\x1b[>7u"
        );
        assert_eq!(
            written(b"\x1b[?1049h\x1b[>7u\x1b[<u\x1b[?1049l"),
            "\x1b[?1049l"
        );
        assert_eq!(written(b"\x1b=\x1b[4 q"), "\x1b=\x1b[4 q");
        assert_eq!(written(b"\x1b[31m\x1b[1mx"), "\x1b[31m\x1b[1m");
        assert_eq!(written(b"\x1b[31mx\x1b[0;32m"), "\x1b[0;32m");
        assert_eq!(written(b"\x1b[31mx\x1b[m\x1b[>4;1m"), "");
        assert_eq!(written(b"\x1b[?25l\x1b]2;t\x07\x1bc"), "", "a full reset");
        for cut in [&b"\x1b"[..], b"\x1b[", b"\x1b[3", b"\x1b]2;half"] {
            assert_eq!(written(cut), "");
        }
    }

    #[test]
    fn output_is_given_back_at_the_sizes_it_was_drawn_at() {
        let size = |columns| Size { columns, rows: 24 };
        let mut replay = Replay::default();
        replay.resized(size(80));
        replay.resized(size(200));
        replay.push(b"wide\n");
        replay.resized(size(200));
        replay.resized(size(40));
        replay.push(b"narrow\n");
        assert_eq!(
            replay.snapshot_by_size(),
            [
                (size(200), b"wide\n".to_vec()),
                (size(40), b"narrow\n".to_vec())
            ]
        );
        for _ in 0..20 {
            replay.push_within(b"narrow\n", 40);
        }
        let pieces = replay.snapshot_by_size();
        assert_eq!(pieces.len(), 1, "nothing is left of the wide one");
        assert_eq!(pieces[0].0, size(40));
        assert_eq!(pieces[0].1, replay.snapshot());

        for columns in 100..300 {
            replay.resized(size(columns));
            replay.push(b"x");
        }
        let pieces = replay.snapshot_by_size();
        assert_eq!(pieces.len(), MAX_SIZES);
        assert_eq!(pieces.last().map(|(last, _)| *last), Some(size(299)));
        let all: Vec<u8> = pieces.into_iter().flat_map(|(_, bytes)| bytes).collect();
        assert_eq!(all, replay.snapshot());
    }

    #[test]
    fn output_without_a_line_break_is_still_bounded() {
        let mut replay = Replay::default();
        for _ in 0..50 {
            replay.push_within(&[b'x'; 30], 100);
        }
        assert!(replay.snapshot().len() <= 100);
    }
}
