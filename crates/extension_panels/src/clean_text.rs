//! Text an extension wrote, made safe to read: nothing in it is hidden or
//! turns the text around it.

use github_ui::reveal_hidden_characters;
use ui::SharedString;

/// Text that may have several lines. Line breaks and tabs are kept.
pub(crate) fn clean_text(text: &str) -> String {
    let mut cleaned = String::with_capacity(text.len());
    for (index, line) in text.split('\n').enumerate() {
        if index > 0 {
            cleaned.push('\n');
        }
        let line = line.strip_suffix('\r').unwrap_or(line);
        for (index, piece) in line.split('\t').enumerate() {
            if index > 0 {
                cleaned.push('\t');
            }
            cleaned.push_str(&reveal_hidden_characters(piece));
        }
    }
    cleaned
}

/// Text for a place that has one line, such as a button.
pub(crate) fn clean_line(text: &str) -> String {
    let line = text.replace(['\r', '\n', '\t'], " ");
    reveal_hidden_characters(&line).into_owned()
}

/// A name of at most `max_characters`, or `None` when nothing is left of it.
pub(crate) fn clean_name(text: &str, max_characters: usize) -> Option<SharedString> {
    // Cut before cleaning too, so a name of many megabytes costs nothing.
    let text = util::truncate_and_trailoff(text.trim(), max_characters);
    let name = util::truncate_and_trailoff(clean_line(&text).trim(), max_characters);
    (!name.is_empty()).then(|| name.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hidden_characters_are_shown_and_line_breaks_stay() {
        assert_eq!(
            clean_text("one\r\n\ttwo\u{202E}three\u{7}"),
            "one\n\ttwo<U+202E>three<U+0007>"
        );
        assert_eq!(clean_line("Save\nall\u{200B}"), "Save all<U+200B>");
    }

    #[test]
    fn names_are_cut_and_empty_ones_refused() {
        assert_eq!(clean_name("  \n ", 10), None);
        assert_eq!(clean_name("Notes", 10), Some("Notes".into()));
        let long = clean_name(&"n".repeat(1000), 10).unwrap();
        assert!(long.chars().count() <= 11, "{long}");
    }
}
