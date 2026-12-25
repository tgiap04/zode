//! Words a provider or a program sent, before the screen or a file gets them.
//! Nothing says that they are short, or that they are what they look like.

use gpui::SharedString;

use crate::{Outcome, Reading, usage_parts::Part};

/// Longer than every message of Zode's own.
const MESSAGE_LENGTH: usize = 240;
/// A plan's or a model's name.
const NAME_LENGTH: usize = 80;

/// What `text` says first, as one line of characters that can be seen. Not cut
/// yet: a secret is to be taken out of the whole of it, or a part could stay.
fn first_line(text: &str) -> String {
    lines(text)
        .find(|line| !line.is_empty())
        .unwrap_or_default()
}

/// What `text` says first with the secrets `redact` finds taken out, those that
/// the end of a line breaks in two among them.
pub(crate) fn first_line_without(text: &str, redact: impl Fn(&str) -> String) -> String {
    let joined = redact(&lines(text).collect::<String>());
    let apart: String = lines(text).map(|line| redact(&line)).collect();
    if joined == apart {
        redact(&first_line(text))
    } else {
        joined
    }
}

/// The lines of `text`, without the characters that cannot be seen.
fn lines(text: &str) -> impl Iterator<Item = String> + '_ {
    text.split(|character| {
        matches!(
            character,
            '\n' | '\r' | '\u{b}' | '\u{c}' | '\u{85}' | '\u{2028}' | '\u{2029}'
        )
    })
    .map(|line| {
        let seen: String = line
            .chars()
            .map(|character| if character == '\t' { ' ' } else { character })
            .filter(|character| !is_unseen(*character))
            .collect();
        seen.trim().to_string()
    })
}

/// Control characters, and those that turn the direction of the text round or
/// have no width, by which words can pass for others.
fn is_unseen(character: char) -> bool {
    character.is_control()
        || matches!(
            character,
            '\u{ad}'
                | '\u{34f}'
                | '\u{61c}'
                | '\u{180e}'
                | '\u{200b}'..='\u{200f}'
                | '\u{202a}'..='\u{202e}'
                | '\u{2060}'..='\u{206f}'
                | '\u{fe00}'..='\u{fe0f}'
                | '\u{feff}'
        )
}

pub(crate) fn message(text: SharedString) -> SharedString {
    shown(text, MESSAGE_LENGTH)
}

pub(crate) fn name(text: SharedString) -> SharedString {
    shown(text, NAME_LENGTH)
}

fn shown(text: SharedString, limit: usize) -> SharedString {
    let line = first_line(&text);
    if line.chars().nth(limit).is_some() {
        let kept: String = line.chars().take(limit - 1).collect();
        format!("{kept}…").into()
    } else if line == text.as_str() {
        text
    } else {
        line.into()
    }
}

impl Outcome {
    /// With the names in a reading fit to be shown and saved. A failure is made
    /// so to begin with.
    pub(crate) fn with_plain_names(self) -> Self {
        let Self::Windows(mut reading) = self else {
            return self;
        };
        let Reading { windows, plan, .. } = &mut reading;
        let labels = windows.iter_mut().map(|window| &mut window.label);
        for held in labels.chain([plan]) {
            *held = held.take().map(name).filter(|name| !name.is_empty());
        }
        Self::Windows(reading)
    }
}

impl Part {
    pub(crate) fn with_plain_names(mut self) -> Self {
        let (Self::Claude { outcome, .. } | Self::Codex { outcome, .. } | Self::Local(_, outcome)) =
            &mut self;
        *outcome = std::mem::replace(outcome, Outcome::Absent).with_plain_names();
        self
    }
}
