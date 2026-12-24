//! A seeded search for texts that a formatting command breaks. What it asserts is worked out here,
//! apart from the guard that the commands themselves run behind.

use std::ops::Range;

use markdown::parser::PARSE_OPTIONS;
use pulldown_cmark::{Event, Parser, Tag};

use crate::markdown_formatting::{Command, FormatEdit, LinePrefix, Surroundings, format};

const COMMANDS: [Command; 12] = [
    Command::Wrap("**"),
    Command::Wrap("_"),
    Command::Wrap("~~"),
    Command::Wrap("`"),
    Command::Link,
    Command::Prefix(LinePrefix::Body),
    Command::Prefix(LinePrefix::Heading(1)),
    Command::Prefix(LinePrefix::Heading(3)),
    Command::Prefix(LinePrefix::Bullet),
    Command::Prefix(LinePrefix::Numbered),
    Command::Prefix(LinePrefix::Task),
    Command::Prefix(LinePrefix::Quote),
];

/// A xorshift generator: the same seed gives the same texts on every machine.
struct Random(u64);

impl Random {
    fn below(&mut self, limit: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % limit as u64) as usize
    }

    fn one_in(&mut self, chances: usize) -> bool {
        self.below(chances) == 0
    }

    fn pick<'a>(&mut self, choices: &[&'a str]) -> &'a str {
        choices[self.below(choices.len())]
    }
}

fn words(random: &mut Random) -> String {
    const WORDS: [&str; 30] = [
        "a",
        "b c",
        "đoạn",
        "🎉 x",
        "e\u{301}",
        "二三",
        "`k`",
        "`` ` ``",
        "**w**",
        "_i_",
        "~~s~~",
        "[l](u)",
        "![i](p)",
        "[r][d]",
        "[d]",
        "<https://a.b>",
        "[^1]",
        "<b>t</b>",
        "<br>",
        "&amp;",
        "&copy;",
        "\\",
        "\\*",
        "*",
        "`",
        "\"q\"",
        "--",
        "2. n",
        "- m",
        "x_y_z",
    ];
    let count = 1 + random.below(3);
    let words = (0..count).map(|_| random.pick(&WORDS)).collect::<Vec<_>>();
    // Of brackets next to each other, what refers to what depends on the rest of the document.
    let brackets = words.iter().any(|word| word.contains('['));
    let words = words.join(if !brackets && random.one_in(4) {
        ""
    } else {
        " "
    });
    // The parser itself panics on a task whose title is one backslash with an underline below it.
    if words.trim_end() == "\\" {
        "a\\".to_string()
    } else {
        words
    }
}

/// A few blocks, most of them started inside of the ones above.
fn document(random: &mut Random) -> String {
    const MARKERS: [&str; 12] = [
        "- ", "* ", "+ ", "1. ", "10. ", "2) ", "- [ ] ", "* [x] ", "-\t", "-   ", "> ", "[^1]: ",
    ];
    let mut text = String::new();
    // What a line has to start with to be inside of the innermost block.
    let mut inside: Vec<String> = Vec::new();
    for _ in 0..1 + random.below(7) {
        while !inside.is_empty() && random.one_in(3) {
            inside.pop();
        }
        let mut indent = inside.concat();
        if random.one_in(8) {
            indent = indent.replace("    ", "\t").replace("  ", "\t");
        }
        let line = words(random);
        let block = match random.below(20) {
            0 => format!("{line}\n==="),
            1 => format!("{line}\n---"),
            2 => format!("## {line}"),
            3 => "---".to_string(),
            4 => format!("```\n{line}\n```"),
            5 => format!("\n    {line}"),
            6 => format!(
                "\n| a | {} |\n|---|---|\n| {} | 2 |",
                "đ",
                random.pick(&["", "x"])
            ),
            7 => "[d]: u".to_string(),
            8 => format!("\n[d]: u 't'\n{line}"),
            9 => format!("<div>\n{line}\n</div>"),
            10 => String::new(),
            11 => {
                // Not indented as far as the text it runs on from.
                text += &format!("{line}\n");
                continue;
            }
            12 | 13 => format!("{line}\n{}", words(random)),
            _ => {
                let marker = random.pick(&MARKERS);
                text += &format!("{indent}{marker}{line}\n");
                if random.one_in(3) {
                    text += &format!("{}\n", indent.trim_end());
                }
                inside.push(match marker {
                    "> " => "> ".to_string(),
                    "[^1]: " => String::new(),
                    "- [ ] " | "* [x] " => "  ".to_string(),
                    "-\t" => "\t".to_string(),
                    _ => " ".repeat(marker.len()),
                });
                continue;
            }
        };
        for line in block.split('\n') {
            text += if line.is_empty() {
                indent.trim_end()
            } else {
                &indent
            };
            text += line;
            text += "\n";
        }
        if random.one_in(2) {
            text += indent.trim_end();
            text += "\n";
        }
    }
    if random.one_in(2) {
        text.pop();
    }
    text
}

/// The lines of each top-level block.
fn blocks(text: &str) -> Vec<Range<usize>> {
    let mut blocks = Vec::new();
    let mut depth = 0usize;
    for (event, range) in Parser::new_ext(text, PARSE_OPTIONS).into_offset_iter() {
        let starts = depth == 0 && !matches!(event, Event::End(_));
        match event {
            Event::Start(_) => depth += 1,
            Event::End(_) => depth -= 1,
            _ => {}
        }
        if starts {
            let content = range.start + text[range.clone()].trim_end().len();
            blocks.push(lines_of(text, &(range.start..content)));
        }
    }
    blocks
}

fn lines_of(text: &str, range: &Range<usize>) -> Range<usize> {
    let start = text[..range.start].rfind('\n').map_or(0, |at| at + 1);
    let end = text[range.end..]
        .find('\n')
        .map_or(text.len(), |at| range.end + at);
    start..end
}

fn applied(text: &str, format: &FormatEdit) -> String {
    let mut result = text.to_string();
    for (range, replacement) in format.edits.iter().rev() {
        result.replace_range(range.clone(), replacement);
    }
    result
}

/// What a reader sees of `text`, less the spaces, with what no command may add or remove.
fn shown(text: &str) -> (String, Vec<String>) {
    let parser = Parser::new_ext(text, PARSE_OPTIONS);
    let mut kept = parser
        .reference_definitions()
        .iter()
        .map(|(label, _)| label.to_string())
        .collect::<Vec<_>>();
    kept.sort();
    let mut shown = String::new();
    for event in parser {
        match event {
            Event::Start(Tag::CodeBlock(_)) => kept.push("code".to_string()),
            Event::Start(Tag::Table(_)) => kept.push("table".to_string()),
            Event::Start(Tag::HtmlBlock) => kept.push("html".to_string()),
            Event::Start(Tag::FootnoteDefinition(label)) => kept.push(format!("note {label}")),
            Event::Rule => kept.push("divider".to_string()),
            Event::Text(text) | Event::Code(text) | Event::Html(text) | Event::InlineHtml(text) => {
                shown.extend(text.chars().filter(|character| {
                    // A dash or a quote is shown as whatever suits the text next to it.
                    !character.is_whitespace() && !"“”‘’\"'–—-".contains(*character)
                }))
            }
            _ => {}
        }
    }
    (shown, kept)
}

/// The lines of `text` that are not blank, a line with only quote markers being so: how many quote
/// markers each has, and what follows. Its indentation does not count, since a line that ran on
/// into a paragraph is indented as part of an item, and then not.
fn written(text: &str) -> Vec<(usize, &str)> {
    text.split('\n')
        .map(|line| {
            let written = line.trim_start_matches(['>', ' ', '\t']);
            let quotes = &line[..line.len() - written.len()];
            (quotes.matches('>').count(), written)
        })
        .filter(|(_, written)| !written.is_empty())
        .collect()
}

/// What is wrong with what `command` did, if anything.
fn problem(
    command: Command,
    text: &str,
    block: &Range<usize>,
    selection: &Range<usize>,
) -> Option<String> {
    let surroundings = Surroundings {
        before: &text[..block.start],
        after: &text[block.end..],
    };
    let run =
        |inner: &str, selection: Range<usize>| format(command, inner, selection, surroundings);
    let inner = &text[block.clone()];
    let format = run(inner, selection.clone());
    if format.edits.is_empty() {
        return (format.selection != *selection).then(|| "moved the selection".to_string());
    }
    let mut end = 0;
    for (range, _) in &format.edits {
        if range.start < end || inner.get(range.clone()).is_none() {
            return Some("edits out of order or off a character".to_string());
        }
        end = range.end;
    }
    let result = applied(inner, &format);
    if result.get(format.selection.clone()).is_none() {
        return Some("selection off a character".to_string());
    }

    let selected = lines_of(inner, selection);
    let touched = blocks(text)
        .into_iter()
        .map(|lines| {
            lines.start.max(block.start) - block.start
                ..lines.end.min(block.end).max(block.start) - block.start
        })
        .filter(|lines| lines.start <= selected.end && selected.start <= lines.end)
        .fold(selected.clone(), |all, lines| {
            all.start.min(lines.start)..all.end.max(lines.end)
        });
    if format
        .edits
        .iter()
        .any(|(range, _)| range.start < touched.start || touched.end < range.end)
    {
        return Some("changed another block".to_string());
    }

    let chosen = &inner[selection.clone()];
    let at_a_cursor = chosen.trim().is_empty();
    let whole = |inner: &str| [surroundings.before, inner, surroundings.after].concat();
    let types_text = match command {
        Command::Wrap("`") => true,
        Command::Wrap(_) | Command::Link => at_a_cursor,
        // Alone on a line, some markers only read as one once there is text after them.
        Command::Prefix(_) => written(&inner[lines_of(inner, selection)]).is_empty(),
    };
    if !types_text {
        let (before, after) = (shown(text), shown(&whole(&result)));
        if before != after {
            return Some(format!("shows {after:?}\n instead of {before:?}"));
        }
    }

    let only_added = format.edits.iter().all(|(range, _)| range.is_empty());
    let lines = &inner[lines_of(inner, selection)];
    let has_a_marker = |markers: &[char]| {
        lines.split('\n').any(|line| {
            line.trim_start_matches(['>', ' ', '\t'])
                .starts_with(markers)
        })
    };
    // Where some of it was formatted before, taking the format off takes off more than was added.
    let toggles = match command {
        Command::Prefix(LinePrefix::Body) => false,
        Command::Prefix(LinePrefix::Quote) => !lines.contains('>'),
        Command::Prefix(LinePrefix::Heading(_)) => !has_a_marker(&['#']),
        Command::Prefix(_) => !has_a_marker(&[
            '-', '*', '+', '0', '1', '2', '3', '4', '5', '6', '7', '8', '9',
        ]),
        Command::Wrap("_") => !chosen.contains(['_', '*']),
        Command::Wrap(marker) => !chosen.contains(marker),
        // The label and the address are placeholders, and each link comes off on its own.
        Command::Link => !at_a_cursor && format.edits.len() == 2,
    };
    if only_added && toggles {
        let again = run(&result, format.selection);
        let back = applied(&result, &again);
        // A blank line that keeps two blocks apart stays.
        if !again.edits.is_empty() && written(&back) != written(inner) {
            return Some(format!("did {result:?}\n and then {back:?}"));
        }
    }
    None
}

/// Runs `cases` random commands, giving how many of them did something and the ones that went
/// wrong.
pub(crate) fn search(seed: u64, cases: usize) -> (usize, Vec<(Command, String, String)>) {
    let mut random = Random(seed);
    let mut acted = 0;
    let mut problems = Vec::new();
    for _ in 0..cases {
        let text = document(&mut random);
        let mut candidates = blocks(&text);
        candidates.retain(|block| block.start <= block.end);
        let block = if candidates.is_empty() || random.one_in(3) {
            0..text.len()
        } else {
            candidates.swap_remove(random.below(candidates.len()))
        };
        let inner = &text[block.clone()];
        let offsets = inner
            .char_indices()
            .map(|(at, _)| at)
            .chain([inner.len()])
            .collect::<Vec<_>>();
        let first = offsets[random.below(offsets.len())];
        let second = offsets[random.below(offsets.len())];
        let selection = match random.below(3) {
            0 => first..first,
            1 => 0..inner.len(),
            _ => first.min(second)..first.max(second),
        };
        let command = COMMANDS[random.below(COMMANDS.len())];
        let format = format(command, inner, selection.clone(), Surroundings::default());
        acted += usize::from(!format.edits.is_empty());
        if let Some(problem) = problem(command, &text, &block, &selection) {
            let mut marked = text.clone();
            for (at, mark) in [
                (block.end, "⟧"),
                (block.start + selection.end, "»"),
                (block.start + selection.start, "«"),
                (block.start, "⟦"),
            ] {
                marked.insert_str(at, mark);
            }
            problems.push((command, marked, problem));
        }
    }
    (acted, problems)
}

#[test]
fn random_commands_on_random_texts_do_no_harm() {
    let mut acted = 0;
    for seed in [0x9e37_79b9_7f4a_7c15, 0x2545_f491_4f6c_dd1d, 7, 20_261_224] {
        let (changed, problems) = search(seed, 1_000);
        acted += changed;
        if let Some((command, text, problem)) = problems.first() {
            panic!("seed {seed}: {command:?} on {text:?}\n {problem}");
        }
    }
    // The commands are not kept safe by doing nothing.
    assert!(acted > 1_500, "only {acted} of 4000 commands did anything");
}
