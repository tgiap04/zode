//! The end of an agent's output, kept so that a tab opened later can draw what
//! it missed.

use std::collections::{BTreeMap, VecDeque};

/// Some thousands of lines of a busy TUI.
pub(crate) const MAX_BYTES: usize = 2 * 1024 * 1024;

#[derive(Default)]
pub(crate) struct Replay {
    bytes: VecDeque<u8>,
    /// Terminal modes -- the alternate screen, mouse reporting, bracketed
    /// paste -- set by output that has been dropped since. Without them what
    /// is left would be drawn, and typed at, in the wrong ones.
    modes: BTreeMap<String, bool>,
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
        note_modes(&dropped, &mut self.modes);
    }

    pub(crate) fn snapshot(&self) -> Vec<u8> {
        let mut snapshot = Vec::with_capacity(self.bytes.len() + 64);
        for (mode, on) in &self.modes {
            snapshot.extend_from_slice(b"\x1b[?");
            snapshot.extend_from_slice(mode.as_bytes());
            snapshot.push(if *on { b'h' } else { b'l' });
        }
        let (front, back) = self.bytes.as_slices();
        snapshot.extend_from_slice(front);
        snapshot.extend_from_slice(back);
        snapshot
    }
}

/// Records every `ESC [ ? <modes> h` and `l`.
fn note_modes(output: &[u8], modes: &mut BTreeMap<String, bool>) {
    let mut rest = output;
    while let Some(start) = rest.windows(3).position(|window| window == b"\x1b[?") {
        rest = &rest[start + 3..];
        let length = rest
            .iter()
            .take_while(|byte| byte.is_ascii_digit() || **byte == b';')
            .count();
        let on = match rest.get(length) {
            Some(b'h') => true,
            Some(b'l') => false,
            _ => continue,
        };
        for mode in String::from_utf8_lossy(&rest[..length]).split(';') {
            // Synchronized output lasts one frame. Replaying its start with
            // the end already in the output would only hold the drawing back.
            if !mode.is_empty() && mode != "2026" {
                modes.insert(mode.to_string(), on);
            }
        }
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
        let mut modes = BTreeMap::new();
        note_modes(b"\x1b[?1049hx\x1b[?1049l\x1b[?", &mut modes);
        assert_eq!(
            modes.into_iter().collect::<Vec<_>>(),
            [("1049".to_string(), false)]
        );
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
