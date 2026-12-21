//! The end of a failed GitHub Actions job's log: what an agent needs to see
//! why the job failed, without the megabytes of setup before it.

use url::Url;

use crate::model::RepositoryId;

/// How much of a log's end is kept while it streams in.
pub const TAIL_BYTES: usize = 64 * 1024;
/// Past this the download stops: a log this long is not read to its end.
pub const MAX_LOG_BYTES: u64 = 64 * 1024 * 1024;

const TAIL_LINES: usize = 200;
const TAIL_TEXT_BYTES: usize = 16 * 1024;
const EARLIER_ERROR_LINES: usize = 20;

/// The Actions job behind a check's details link, when the check is one of
/// this repository's own Actions jobs:
/// `https://github.com/{owner}/{name}/actions/runs/{run}/job/{job}`.
pub fn actions_job_id(details_url: &str, repository: &RepositoryId) -> Option<u64> {
    let url = Url::parse(details_url).ok()?;
    if url.scheme() != "https" || url.host_str() != Some("github.com") {
        return None;
    }
    let segments: Vec<&str> = url.path_segments()?.collect();
    match segments.as_slice() {
        [owner, name, "actions", "runs", _, "job", job, ..]
            if owner.eq_ignore_ascii_case(repository.owner())
                && name.eq_ignore_ascii_case(repository.name()) =>
        {
            job.parse().ok()
        }
        _ => None,
    }
}

/// The last lines of `log`, with each line's timestamp, colour codes and
/// control characters taken off, within [`TAIL_LINES`] lines and
/// [`TAIL_TEXT_BYTES`]; `##[error]` lines from before that window are put
/// first, since a failure often prints its cause long before the cleanup that
/// ends the log.
///
/// Control characters go because the text is typed into an agent's terminal,
/// where an escape sequence or a Ctrl-C from a log would act rather than read.
pub fn failure_tail(log: &str) -> String {
    let cleaned = clean_text(log);
    let lines: Vec<&str> = cleaned.lines().map(strip_timestamp).collect();
    let mut start = lines.len();
    let mut bytes = 0;
    while start > 0 && lines.len() - start < TAIL_LINES {
        let next = lines[start - 1].len() + 1;
        if bytes + next > TAIL_TEXT_BYTES {
            break;
        }
        bytes += next;
        start -= 1;
    }
    // A last line longer than the whole budget still shows its end, rather
    // than leaving the excerpt with nothing in it.
    let mut cut_last_line = None;
    if start == lines.len()
        && let Some(last) = lines.last()
    {
        let mut from = last.len().saturating_sub(TAIL_TEXT_BYTES);
        while !last.is_char_boundary(from) {
            from += 1;
        }
        cut_last_line = Some(&last[from..]);
        start = lines.len() - 1;
    }
    let earlier_errors: Vec<&str> = lines[..start]
        .iter()
        .copied()
        .filter(|line| line.contains("##[error]"))
        .collect();
    let skip = earlier_errors.len().saturating_sub(EARLIER_ERROR_LINES);
    let mut tail = String::new();
    if !earlier_errors.is_empty() {
        tail.push_str("[errors from earlier in the log]\n");
        for line in &earlier_errors[skip..] {
            tail.push_str(line);
            tail.push('\n');
        }
        tail.push_str("[end of the log]\n");
    } else if start > 0 {
        tail.push_str("[earlier lines left out]\n");
    }
    match cut_last_line {
        Some(end) => {
            tail.push_str("[the start of this line is left out]\n");
            tail.push_str(end);
            tail.push('\n');
        }
        None => {
            for line in &lines[start..] {
                tail.push_str(line);
                tail.push('\n');
            }
        }
    }
    tail
}

/// `text` without ANSI escape sequences, without control characters other
/// than newlines and tabs, and without invisible format characters: bidi
/// overrides and zero-width characters would make what the user reads differ
/// from what the agent is given. Line and paragraph separators become
/// newlines.
pub fn clean_text(text: &str) -> String {
    let mut cleaned = String::with_capacity(text.len());
    let mut characters = text.chars().peekable();
    while let Some(character) = characters.next() {
        match character {
            '\u{1b}' => match characters.peek() {
                Some('[') => {
                    characters.next();
                    skip_control_sequence(&mut characters);
                }
                Some(']' | 'P' | 'X' | '^' | '_') => {
                    characters.next();
                    skip_control_string(&mut characters);
                }
                // Any other escape is two characters long, but a line break
                // after a stray ESC is text and stays.
                _ => {
                    characters.next_if(|next| !next.is_control());
                }
            },
            '\u{9b}' => skip_control_sequence(&mut characters),
            '\u{90}' | '\u{98}' | '\u{9d}' | '\u{9e}' | '\u{9f}' => {
                skip_control_string(&mut characters)
            }
            '\n' | '\t' => cleaned.push(character),
            '\u{2028}' | '\u{2029}' => cleaned.push('\n'),
            character if character.is_control() || is_format_character(character) => {}
            character => cleaned.push(character),
        }
    }
    cleaned
}

/// Skips a CSI's parameters and its final byte. A character that cannot be
/// part of one ends it unread, so a broken sequence never eats a newline.
fn skip_control_sequence(characters: &mut std::iter::Peekable<std::str::Chars<'_>>) {
    while let Some(&next) = characters.peek() {
        if ('@'..='~').contains(&next) {
            characters.next();
            return;
        }
        if !(' '..='?').contains(&next) {
            return;
        }
        characters.next();
    }
}

/// Skips an OSC, DCS or similar string with its payload, up to BEL or ST.
/// One that never ends stops at the line break, which is kept.
fn skip_control_string(characters: &mut std::iter::Peekable<std::str::Chars<'_>>) {
    while let Some(&next) = characters.peek() {
        match next {
            '\n' => return,
            '\u{7}' | '\u{9c}' => {
                characters.next();
                return;
            }
            '\u{1b}' => {
                characters.next();
                characters.next_if_eq(&'\\');
                return;
            }
            _ => {
                characters.next();
            }
        }
    }
}

/// The Unicode format characters (general category Cf), which render as
/// nothing or reorder the text around them.
fn is_format_character(character: char) -> bool {
    matches!(
        character,
        '\u{ad}'
            | '\u{600}'..='\u{605}'
            | '\u{61c}'
            | '\u{6dd}'
            | '\u{70f}'
            | '\u{890}'..='\u{891}'
            | '\u{8e2}'
            | '\u{180e}'
            | '\u{200b}'..='\u{200f}'
            | '\u{202a}'..='\u{202e}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{206f}'
            | '\u{feff}'
            | '\u{fff9}'..='\u{fffb}'
            | '\u{110bd}'
            | '\u{110cd}'
            | '\u{13430}'..='\u{1343f}'
            | '\u{1bca0}'..='\u{1bca3}'
            | '\u{1d173}'..='\u{1d17a}'
            | '\u{e0001}'
            | '\u{e0020}'..='\u{e007f}'
    )
}

/// A code fence longer than any run of backticks in `text`, so text that
/// holds one cannot close the block early.
pub fn fence_for(text: &str) -> String {
    let mut longest = 0;
    let mut run = 0;
    for character in text.chars() {
        if character == '`' {
            run += 1;
            longest = longest.max(run);
        } else {
            run = 0;
        }
    }
    "`".repeat((longest + 1).max(3))
}

/// GitHub starts every line with `2024-01-02T03:04:05.1234567Z `.
fn strip_timestamp(line: &str) -> &str {
    match line.split_once(' ') {
        Some((stamp, rest))
            if stamp.len() >= 20 && stamp.ends_with('Z') && stamp.as_bytes()[4] == b'-' =>
        {
            rest
        }
        _ => line,
    }
}

/// Keeps the last `capacity` bytes of what is pushed into it, so a log of
/// any length costs a fixed amount of memory.
pub struct TailBuffer {
    bytes: Vec<u8>,
    capacity: usize,
    /// The last byte dropped off the front, to tell whether the kept text
    /// starts on a line of its own or part-way through one.
    last_dropped: Option<u8>,
}

impl TailBuffer {
    pub fn new(capacity: usize) -> Self {
        Self {
            bytes: Vec::with_capacity(capacity * 2),
            capacity,
            last_dropped: None,
        }
    }

    /// A buffer for text that starts right after `byte` of a longer file, so
    /// `into_text` knows whether that text starts part-way through a line.
    pub fn after(byte: u8, capacity: usize) -> Self {
        Self {
            last_dropped: Some(byte),
            ..Self::new(capacity)
        }
    }

    pub fn push(&mut self, chunk: &[u8]) {
        self.bytes.extend_from_slice(chunk);
        if self.bytes.len() > self.capacity * 2 {
            self.drop_to_capacity();
        }
    }

    fn drop_to_capacity(&mut self) {
        let excess = self.bytes.len().saturating_sub(self.capacity);
        if excess > 0 {
            self.last_dropped = Some(self.bytes[excess - 1]);
            self.bytes.drain(..excess);
        }
    }

    /// The kept bytes as text, without the partial line the cut left at its
    /// start.
    pub fn into_text(mut self) -> String {
        self.drop_to_capacity();
        let text = String::from_utf8_lossy(&self.bytes).into_owned();
        match (self.last_dropped, text.find('\n')) {
            // A newline only at the very end means the cut fell inside the
            // last line; its end is all there is to show.
            (Some(byte), Some(newline)) if byte != b'\n' && newline + 1 < text.len() => {
                text[newline + 1..].to_string()
            }
            _ => text,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repository() -> RepositoryId {
        RepositoryId::new("octo", "repo").unwrap()
    }

    #[test]
    fn a_job_id_is_read_only_from_actions_links_of_this_repository() {
        let repository = repository();
        assert_eq!(
            actions_job_id(
                "https://github.com/Octo/Repo/actions/runs/12/job/345?pr=7",
                &repository
            ),
            Some(345)
        );
        for url in [
            "https://github.com/other/repo/actions/runs/12/job/345",
            "http://github.com/octo/repo/actions/runs/12/job/345",
            "https://evil.example/octo/repo/actions/runs/12/job/345",
            "https://github.com/octo/repo/runs/345",
            "https://github.com/octo/repo/actions/runs/12/job/x",
            "not a url",
        ] {
            assert_eq!(actions_job_id(url, &repository), None, "{url}");
        }
    }

    #[test]
    fn a_short_log_is_kept_whole_without_timestamps() {
        let log = "2024-01-02T03:04:05.1234567Z Run cargo test\n2024-01-02T03:04:06.0000000Z ##[error]boom\nplain line";
        assert_eq!(
            failure_tail(log),
            "Run cargo test\n##[error]boom\nplain line\n"
        );
    }

    #[test]
    fn a_long_log_keeps_its_end_and_the_errors_before_it() {
        let mut log = String::from("##[error]the real cause\n");
        for index in 0..1_000 {
            log.push_str(&format!("noise {index}\n"));
        }
        let tail = failure_tail(&log);
        assert!(tail.starts_with("[errors from earlier in the log]\n##[error]the real cause\n"));
        assert!(tail.ends_with("noise 999\n"));
        assert!(
            !tail.contains("noise 799\n"),
            "only the last {TAIL_LINES} lines"
        );
        assert!(tail.contains("noise 800\n"));
    }

    #[test]
    fn a_log_of_long_lines_is_cut_by_size_and_says_so() {
        let line = "x".repeat(4_000);
        let log = format!("{line}\n{line}\n{line}\n{line}\n{line}\n");
        let tail = failure_tail(&log);
        assert!(tail.starts_with("[earlier lines left out]\n"));
        assert!(tail.len() <= TAIL_TEXT_BYTES + 64);
    }

    #[test]
    fn colour_codes_and_control_characters_are_taken_out() {
        let log = "\u{1b}[36;1mcargo test\u{1b}[0m\r\n\u{3}\u{4}done\tok\u{7}\n";
        assert_eq!(failure_tail(log), "cargo test\ndone\tok\n");
    }

    #[test]
    fn a_last_line_longer_than_the_budget_keeps_its_end() {
        let log = format!("first\n{}END\n", "x".repeat(TAIL_TEXT_BYTES * 2));
        let tail = failure_tail(&log);
        assert!(
            tail.starts_with("[earlier lines left out]\n[the start of this line is left out]\n")
        );
        assert!(tail.ends_with("END\n"));
        assert!(tail.len() <= TAIL_TEXT_BYTES + 128);
    }

    #[test]
    fn invisible_format_characters_are_taken_out() {
        let text = "a\u{202E}b\u{2066}c\u{2069}d\u{200B}e\u{FEFF}f\u{E0041}g\u{200F}h";
        assert_eq!(clean_text(text), "abcdefgh");
        assert_eq!(clean_text("one\u{2028}two\u{2029}three"), "one\ntwo\nthree");
    }

    #[test]
    fn a_lone_escape_at_a_line_end_keeps_the_newline() {
        assert_eq!(clean_text("one\u{1b}\ntwo"), "one\ntwo");
        assert_eq!(clean_text("end\u{1b}"), "end");
    }

    #[test]
    fn an_osc_sequence_goes_with_its_payload() {
        assert_eq!(
            clean_text("a\u{1b}]0;evil title\u{7}b\u{1b}]8;;https://x.example\u{1b}\\c"),
            "abc"
        );
        assert_eq!(
            clean_text("a\u{1b}]0;never ended\nb"),
            "a\nb",
            "an unterminated OSC ends at the line"
        );
    }

    #[test]
    fn a_fence_is_longer_than_any_backtick_run() {
        assert_eq!(fence_for("plain"), "```");
        assert_eq!(fence_for("a ```` b `` c"), "`````");
    }

    #[test]
    fn an_empty_log_gives_an_empty_tail() {
        assert_eq!(failure_tail(""), "");
    }

    #[test]
    fn the_buffer_keeps_the_last_bytes_from_the_first_whole_line() {
        let mut buffer = TailBuffer::new(10);
        for chunk in ["aaaa\nbbbb\n", "cccc\n", "dddd\neeee\n"] {
            buffer.push(chunk.as_bytes());
        }
        assert_eq!(buffer.into_text(), "dddd\neeee\n", "cut on a line boundary");

        let mut mid_line = TailBuffer::new(6);
        mid_line.push(b"aaaa\nbbbb\ncc\n");
        assert_eq!(
            mid_line.into_text(),
            "cc\n",
            "the part of `bbbb` left is dropped"
        );

        let mut split_character = TailBuffer::new(4);
        split_character.push("aé\nbcd".as_bytes());
        assert_eq!(
            split_character.into_text(),
            "bcd",
            "a cut character is not kept"
        );

        let mut long_last_line = TailBuffer::new(6);
        long_last_line.push(b"aaaa\nbbbbbbbbbbbbb\n");
        assert_eq!(
            long_last_line.into_text(),
            "bbbbb\n",
            "the end of a last line longer than the buffer is kept"
        );

        let mut small = TailBuffer::new(100);
        small.push(b"one\ntwo\n");
        assert_eq!(
            small.into_text(),
            "one\ntwo\n",
            "nothing cut, nothing dropped"
        );
    }
}
