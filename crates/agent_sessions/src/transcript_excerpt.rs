//! The last things said in a transcript, as plain text: what the history shows
//! of a session, and of one of its subagents, without starting anything.

use anyhow::Result;
use serde_json::Value;
use std::{
    collections::VecDeque,
    fs::File,
    io::{BufRead, BufReader, ErrorKind, Read as _, Seek as _, SeekFrom},
    path::Path,
};

/// A line longer than this is skipped unread: pasted images and whole files
/// returned by tools, not something said.
const MAX_LINE_BYTES: u64 = 2 * 1024 * 1024;

/// Characters of one tool call's input that are shown.
const TOOL_INPUT_CHARS: usize = 160;

/// The fields of a tool call's input that say what it was aimed at, in the
/// order they are tried.
const TOOL_SUBJECTS: [&str; 10] = [
    "command",
    "cmd",
    "file_path",
    "path",
    "pattern",
    "query",
    "url",
    "description",
    "prompt",
    "input",
];

/// Who a line of an excerpt is from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Voice {
    User,
    Agent,
    /// Something the agent did, rather than said.
    Tool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Utterance {
    pub voice: Voice,
    pub text: String,
}

/// How much of a transcript an excerpt holds.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub(crate) utterances: usize,
    pub(crate) characters: usize,
    /// Bytes read from the end of a transcript.
    pub(crate) tail: u64,
    pub(crate) with_tools: bool,
}

impl Limits {
    /// A look at where a session got to.
    pub const PREVIEW: Self = Self {
        utterances: 6,
        characters: 400,
        tail: 1024 * 1024,
        with_tools: false,
    };
    /// What a subagent said and did.
    pub const SUBAGENT: Self = Self {
        utterances: 300,
        characters: 2000,
        tail: 8 * 1024 * 1024,
        with_tools: true,
    };
}

/// The newest [`Limits::utterances`] of what is pushed into it, each cut to
/// [`Limits::characters`].
pub(crate) struct Excerpt {
    kept: VecDeque<Utterance>,
    limits: Limits,
}

impl Excerpt {
    pub(crate) fn new(limits: Limits) -> Self {
        Self {
            kept: VecDeque::new(),
            limits,
        }
    }

    pub(crate) fn say(&mut self, voice: Voice, text: &str) {
        if voice == Voice::Tool && !self.limits.with_tools {
            return;
        }
        let text = plain(text, self.limits.characters);
        if text.is_empty() {
            return;
        }
        if self.kept.len() >= self.limits.utterances {
            self.kept.pop_front();
        }
        self.kept.push_back(Utterance { voice, text });
    }

    /// A tool call: its name, and what it was aimed at when its input says.
    pub(crate) fn did(&mut self, tool: &str, input: Option<&Value>) {
        if !self.limits.with_tools {
            return;
        }
        let parsed = input
            .and_then(Value::as_str)
            .and_then(|text| serde_json::from_str::<Value>(text).ok());
        let subject = parsed.as_ref().or(input).and_then(|input| match input {
            Value::String(text) => Some(text.clone()),
            Value::Object(fields) => {
                TOOL_SUBJECTS
                    .iter()
                    .find_map(|field| match fields.get(*field)? {
                        Value::String(text) => Some(text.clone()),
                        Value::Array(words) => Some(
                            words
                                .iter()
                                .filter_map(Value::as_str)
                                .collect::<Vec<_>>()
                                .join(" "),
                        ),
                        _ => None,
                    })
            }
            _ => None,
        });
        match subject {
            Some(subject) => {
                let subject = plain(&subject, TOOL_INPUT_CHARS);
                self.say(Voice::Tool, &format!("{tool}: {subject}"));
            }
            None => self.say(Voice::Tool, tool),
        }
    }

    /// Oldest first.
    pub(crate) fn into_utterances(self) -> Vec<Utterance> {
        self.kept.into()
    }
}

/// `text` without control characters other than line breaks, trimmed, and cut
/// to `characters`.
fn plain(text: &str, characters: usize) -> String {
    let mut out = String::new();
    let mut count = 0;
    for character in text.trim().chars() {
        let character = match character {
            '\n' => '\n',
            '\t' => ' ',
            character if character.is_control() => continue,
            character => character,
        };
        if count == characters {
            out.push('…');
            break;
        }
        out.push(character);
        count += 1;
    }
    out
}

/// Which part of a transcript to read.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Part {
    /// The whole lines within this many bytes of the start.
    Head(u64),
    /// The whole lines within this many bytes of the end.
    Tail(u64),
}

/// Hands each whole line in `part` of the file at `path` to `read_line`, until
/// it answers `false`. A file that is gone has no lines.
pub(crate) fn for_each_line(
    path: &Path,
    part: Part,
    mut read_line: impl FnMut(&str) -> bool,
) -> Result<()> {
    let mut file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    let length = file.metadata()?.len();
    let (from, bytes, cut_short) = match part {
        Part::Head(bytes) => (0, bytes, length > bytes),
        Part::Tail(bytes) => (length.saturating_sub(bytes), bytes, false),
    };
    // One byte early, so that a read that starts on a line's first byte does
    // not throw that line away as a fragment.
    file.seek(SeekFrom::Start(from.saturating_sub(1)))?;
    let bytes = if from > 0 {
        bytes.saturating_add(1)
    } else {
        bytes
    };
    let mut reader = BufReader::new(file.take(bytes));
    if from > 0 {
        reader.skip_until(b'\n')?;
    }
    let mut line = Vec::new();
    loop {
        line.clear();
        let read = (&mut reader)
            .take(MAX_LINE_BYTES + 1)
            .read_until(b'\n', &mut line)? as u64;
        if read == 0 {
            break;
        }
        if line.last() != Some(&b'\n') {
            if read > MAX_LINE_BYTES {
                reader.skip_until(b'\n')?;
                continue;
            }
            // A head that stops mid-file stops mid-line.
            if cut_short {
                break;
            }
        }
        if let Ok(text) = std::str::from_utf8(&line)
            && !read_line(text)
        {
            break;
        }
    }
    Ok(())
}

/// Reads the end of the JSONL transcript at `path` and hands every whole line
/// to `read_line`. A transcript that is gone says nothing.
pub(crate) fn read_tail(
    path: &Path,
    limits: Limits,
    mut read_line: impl FnMut(&str, &mut Excerpt),
) -> Result<Vec<Utterance>> {
    let mut excerpt = Excerpt::new(limits);
    for_each_line(path, Part::Tail(limits.tail), |line| {
        read_line(line, &mut excerpt);
        true
    })?;
    Ok(excerpt.into_utterances())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn said(line: &str, excerpt: &mut Excerpt) {
        excerpt.say(Voice::User, line);
    }

    fn texts(utterances: &[Utterance]) -> Vec<&str> {
        utterances
            .iter()
            .map(|utterance| utterance.text.as_str())
            .collect()
    }

    fn limits(utterances: usize, tail: u64) -> Limits {
        Limits {
            utterances,
            characters: 5,
            tail,
            with_tools: false,
        }
    }

    #[test]
    fn only_the_newest_are_kept_and_each_is_cut() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("t.jsonl");
        std::fs::write(&path, "one\ntwo\n\nthree-four\nfi\u{1b}ve\n").unwrap();
        let kept = read_tail(&path, limits(2, 1024), said).unwrap();
        assert_eq!(texts(&kept), vec!["three…", "five"]);
    }

    #[test]
    fn a_tail_starting_mid_line_drops_only_the_fragment() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("t.jsonl");
        std::fs::write(&path, "aaaa\nbbbb\ncccc\n").unwrap();
        let mid_line = read_tail(&path, limits(9, 7), said).unwrap();
        assert_eq!(texts(&mid_line), vec!["cccc"]);
        let on_a_line = read_tail(&path, limits(9, 10), said).unwrap();
        assert_eq!(texts(&on_a_line), vec!["bbbb", "cccc"]);
    }

    #[test]
    fn a_missing_transcript_says_nothing_and_a_huge_line_is_passed_over() {
        let directory = tempfile::tempdir().unwrap();
        let missing = directory.path().join("none.jsonl");
        assert!(
            read_tail(&missing, Limits::PREVIEW, said)
                .unwrap()
                .is_empty()
        );
        let path = directory.path().join("huge.jsonl");
        let huge = "x".repeat(MAX_LINE_BYTES as usize + 10);
        std::fs::write(&path, format!("{huge}\nafter\n")).unwrap();
        let limits = Limits {
            tail: 4 * MAX_LINE_BYTES,
            ..Limits::PREVIEW
        };
        let kept = read_tail(&path, limits, said).unwrap();
        assert_eq!(texts(&kept), vec!["after"]);
    }

    #[test]
    fn a_tool_call_is_named_with_its_subject_only_where_tools_are_wanted() {
        let mut preview = Excerpt::new(Limits::PREVIEW);
        preview.did("Bash", Some(&serde_json::json!({ "command": "ls" })));
        assert!(preview.into_utterances().is_empty());

        let mut transcript = Excerpt::new(Limits::SUBAGENT);
        transcript.did("Bash", Some(&serde_json::json!({ "command": "ls" })));
        transcript.did(
            "shell",
            Some(&Value::String(r#"{"command":["git","log"]}"#.to_string())),
        );
        transcript.did("think", None);
        assert_eq!(
            texts(&transcript.into_utterances()),
            vec!["Bash: ls", "shell: git log", "think"]
        );
    }
}
