//! What is done to recognized speech before it is written anywhere.

/// Speech as text that is safe to type: one line, and nothing a terminal or a
/// field would read as a command. Line breaks, tabs, escape sequences and the
/// invisible characters that reorder text become a single space.
pub(crate) fn sanitize(text: &str) -> String {
    let mut clean = String::with_capacity(text.len());
    for character in text.chars() {
        let dropped = character.is_control()
            || character.is_whitespace()
            || matches!(
                character,
                '\u{2028}' | '\u{2029}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
            );
        if !dropped {
            clean.push(character);
        } else if !clean.is_empty() && !clean.ends_with(' ') {
            clean.push(' ');
        }
    }
    if clean.ends_with(' ') {
        clean.pop();
    }
    clean
}

/// The whole of what was said, put together from a recognizer's results.
///
/// Recognizers differ after a pause: some repeat everything said so far in
/// each result, others start over with the new utterance only. Both come out
/// as the same text here.
#[derive(Default)]
pub(crate) struct Transcript {
    settled: String,
    current: String,
    last_utterance: String,
}

impl Transcript {
    pub fn hear(&mut self, text: &str, utterance_ended: bool) -> String {
        let text = text.trim();
        let words = letters(text);
        let settled = letters(&self.settled);
        if !settled.is_empty() && words.starts_with(&settled) {
            self.settled.clear();
        } else if self.current.is_empty()
            && !words.is_empty()
            && words == letters(&self.last_utterance)
        {
            // The last result of a task repeats the utterance that just ended.
            return self.full();
        }
        self.current = text.to_string();
        if utterance_ended {
            self.last_utterance = self.current.clone();
            self.settle();
        }
        self.full()
    }

    /// Keeps what has been heard, so that the next result is read as new
    /// speech.
    pub fn settle(&mut self) {
        self.settled = self.full();
        self.current.clear();
    }

    pub fn full(&self) -> String {
        match (self.settled.is_empty(), self.current.is_empty()) {
            (true, _) => self.current.clone(),
            (_, true) => self.settled.clone(),
            (false, false) => format!("{} {}", self.settled, self.current),
        }
    }
}

fn letters(text: &str) -> String {
    text.chars()
        .filter(|character| character.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_breaks_and_control_characters_never_reach_the_field() {
        assert_eq!(
            sanitize("rm -rf build\r\nyes\n"),
            "rm -rf build yes",
            "no Enter"
        );
        assert_eq!(sanitize("\u{1b}[201~a\u{3}b\u{7f}c\u{9b}d"), "[201~a b c d");
        assert_eq!(sanitize("a\u{2028}b\u{2029}c\td\u{202e}e"), "a b c d e");
        assert_eq!(sanitize(" \n\r\t "), "");
    }

    #[test]
    fn speech_in_any_script_is_kept() {
        let said = "Xin chào, こんにちは 👩\u{200d}💻";
        assert_eq!(sanitize(said), said);
    }

    #[test]
    fn a_recognizer_that_repeats_everything_is_not_written_twice() {
        let mut transcript = Transcript::default();
        transcript.hear("hello", false);
        transcript.hear("Hello.", true);
        assert_eq!(transcript.hear("Hello. How are", false), "Hello. How are");
        assert_eq!(
            transcript.hear("Hello. How are you?", true),
            "Hello. How are you?"
        );
        assert_eq!(
            transcript.hear("Hello. How are you?", true),
            "Hello. How are you?"
        );
    }

    #[test]
    fn a_recognizer_that_starts_over_after_a_pause_loses_nothing() {
        let mut transcript = Transcript::default();
        transcript.hear("open the file", true);
        assert_eq!(transcript.hear("and", false), "open the file and");
        assert_eq!(
            transcript.hear("and run it", true),
            "open the file and run it"
        );
        assert_eq!(
            transcript.hear("and run it", true),
            "open the file and run it",
            "the last result of the task adds nothing"
        );
    }
}
