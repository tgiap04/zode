//! Markdown syntax edits as pure functions over the text of one block. Each returns the smallest
//! replacements that do the job, so untouched text stays byte-identical and cursors stay put.

use std::borrow::Cow;
use std::ops::Range;

use pulldown_cmark::{Event, LinkType, Tag, TagEnd};

use crate::formatting_guard::{
    Events, Leaf, LeafKind, Reading, does_only_what_was_asked, marker_start, unused_character,
};

#[derive(Clone, Copy, Debug)]
pub(crate) enum Command {
    /// Bold, italic, strikethrough or inline code, by the marker it writes.
    Wrap(&'static str),
    Link,
    Prefix(LinePrefix),
}

/// What the document holds right before and after the text being formatted, as far as it can run
/// into it: the neighbouring blocks.
#[derive(Clone, Copy, Default)]
pub(crate) struct Surroundings<'a> {
    pub before: &'a str,
    pub after: &'a str,
}

#[derive(Debug, PartialEq)]
pub(crate) struct FormatEdit {
    /// Replacements in the original text, in ascending order and not overlapping.
    pub edits: Vec<(Range<usize>, String)>,
    /// What should be selected once the edits are applied, in the edited text.
    pub selection: Range<usize>,
}

impl FormatEdit {
    fn unchanged(selection: Range<usize>) -> Self {
        Self {
            edits: Vec::new(),
            selection,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum LinePrefix {
    Body,
    Heading(u8),
    Bullet,
    Numbered,
    Task,
    Quote,
}

impl LinePrefix {
    pub(crate) fn is_list(self) -> bool {
        matches!(self, Self::Bullet | Self::Numbered | Self::Task)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum BlockTemplate {
    Code,
    Table,
    Divider,
    Mermaid,
}

#[derive(Debug, PartialEq)]
pub(crate) struct BlockInsertion {
    /// The text to insert at the requested offset, blank lines around the block included.
    pub text: String,
    /// Where the new block sits once inserted.
    pub block: Range<usize>,
    /// What should be selected, relative to the start of the block.
    pub selection: Range<usize>,
}

/// A formatted stretch of text, as the renderer reads it.
struct Span {
    outer: Range<usize>,
    content: Range<usize>,
}

#[cfg(test)]
thread_local! {
    static PARSES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Reads the text a command is given, once for each command.
fn parse(text: &str, command: Command) -> Option<Reading<'_>> {
    #[cfg(test)]
    PARSES.with(|parses| parses.set(parses.get() + 1));
    Reading::new(text, command, None)
}

/// Formats the `selection` of `text`, or takes the formatting off again. Changes nothing where the
/// result would not read as what was asked, or would change anything else with it.
pub(crate) fn format(
    command: Command,
    text: &str,
    selection: Range<usize>,
    surroundings: Surroundings,
) -> FormatEdit {
    format_in(command, text, &selection, surroundings)
        .unwrap_or_else(|| FormatEdit::unchanged(selection))
}

fn format_in(
    command: Command,
    text: &str,
    selection: &Range<usize>,
    surroundings: Surroundings,
) -> Option<FormatEdit> {
    let selected = text.get(selection.clone())?;
    let Surroundings { before, after } = surroundings;
    let whole = if before.is_empty() && after.is_empty() {
        Cow::Borrowed(text)
    } else {
        Cow::Owned([before, text, after].concat())
    };
    let whole = whole.as_ref();
    let block = before.len()..before.len() + text.len();
    let selection = match command {
        // Markers with a space on their inner side do not bind.
        Command::Wrap(_) | Command::Link => trimmed_selection(selected, selection.clone()),
        Command::Prefix(_) => selection.clone(),
    };
    let selection = selection.start + block.start..selection.end + block.start;

    let empty_pair = match command {
        Command::Wrap(marker) if selection.is_empty() => written_markers(marker)
            .iter()
            .find_map(|marker| remove_surrounding(whole, &selection, marker)),
        _ => None,
    };
    let mut format = if let Some(removal) = empty_pair {
        is_a_pair(command, whole, &block, &removal).then_some(removal)?
    } else {
        let reading = parse(whole, command)?;
        let format = match command {
            Command::Wrap(marker) => toggle_wrap(whole, &reading, &selection, marker),
            Command::Link => toggle_link(whole, &reading, &selection),
            Command::Prefix(prefix) => set_line_prefix(whole, &reading, &selection, prefix),
        }?;
        (!format.edits.is_empty()
            && does_only_what_was_asked(command, whole, &block, &selection, &reading, &format))
        .then_some(format)?
    };
    for (range, _) in &mut format.edits {
        *range = range.start - block.start..range.end - block.start;
    }
    format.selection = format.selection.start - block.start..format.selection.end - block.start;
    Some(format)
}

/// The ways to write what `marker` stands for.
fn written_markers(marker: &str) -> &'static [&'static str] {
    match marker {
        "**" => &["**"],
        "_" => &["_", "*"],
        "~~" => &["~~"],
        _ => &["`"],
    }
}

/// Whether the markers that `removal` takes off would format what is typed between them. On its
/// own an empty pair reads as something else, a divider or the start of a code block.
fn is_a_pair(command: Command, text: &str, block: &Range<usize>, removal: &FormatEdit) -> bool {
    let [(opening, _), (closing, _)] = removal.edits.as_slice() else {
        return false;
    };
    let typed = unused_character(text);
    let length = typed.len_utf8();
    let (Some(before), Some(after)) = (text.get(..opening.end), text.get(closing.start..)) else {
        return false;
    };
    let filled = format!("{before}{typed}{after}");
    let Some(reading) = parse(&filled, command) else {
        return false;
    };
    let content = opening.end..opening.end + length;
    let removal = FormatEdit {
        edits: vec![
            (opening.clone(), String::new()),
            (closing.start + length..closing.end + length, String::new()),
        ],
        selection: opening.start..opening.start + length,
    };
    let block = block.start..block.end + length;
    does_only_what_was_asked(command, &filled, &block, &content, &reading, &removal)
}

/// The stretches of `text` already formatted the way `marker` formats.
fn spans(text: &str, events: &Events, marker: &str) -> Vec<Span> {
    events
        .iter()
        .filter_map(|(event, outer)| {
            let outer = outer.clone();
            let source = text.get(outer.clone())?;
            let run = |character| source.len() - source.trim_start_matches(character).len();
            let length = match (marker, event) {
                ("**", Event::Start(Tag::Strong)) => 2,
                ("_", Event::Start(Tag::Emphasis)) => 1,
                ("~~", Event::Start(Tag::Strikethrough)) => run('~').min(2),
                ("`", Event::Code(_)) => run('`'),
                _ => return None,
            };
            let mut content = outer.start + length..outer.end.checked_sub(length)?;
            if marker == "`" && text.get(content.clone()).is_some_and(is_padded) {
                content = content.start + 1..content.end - 1;
            }
            Some(Span { outer, content })
        })
        .collect()
}

/// Whether the code between two runs of backticks has a space at each end that the renderer drops,
/// which is how code can start or end with a backtick.
fn is_padded(code: &str) -> bool {
    code.starts_with(' ') && code.ends_with(' ') && code.chars().any(|character| character != ' ')
}

/// What goes before and after `code`: one backtick more than the longest run in it, so that none
/// of those closes it, and a space to keep a backtick at either end apart.
fn code_delimiters(code: &str) -> (String, String) {
    let longest_run = code
        .split(|character| character != '`')
        .map(str::len)
        .max()
        .unwrap_or(0);
    let backticks = "`".repeat(longest_run + 1);
    if code.starts_with('`') || code.ends_with('`') {
        (format!("{backticks} "), format!(" {backticks}"))
    } else {
        (backticks.clone(), backticks)
    }
}

struct Link {
    /// The whole of it, and as content its label, which an autolink does not have.
    span: Span,
    /// Whether it is an image or a link, and a link of which type.
    image: bool,
    link_type: LinkType,
}

/// The links and images of the text, one inside another coming first.
fn links(events: &Events) -> Vec<Link> {
    let mut links = Vec::new();
    let mut open: Vec<Link> = Vec::new();
    for (event, range) in events {
        let (link_type, image) = match event {
            Event::Start(Tag::Link { link_type, .. }) => (*link_type, false),
            Event::Start(Tag::Image { link_type, .. }) => (*link_type, true),
            Event::End(TagEnd::Link | TagEnd::Image) => {
                if let Some(link) = open.pop() {
                    if let Some(around) = open.last_mut() {
                        let content = &mut around.span.content;
                        content.end = content.end.max(link.span.outer.end);
                    }
                    links.push(link);
                }
                continue;
            }
            _ => {
                if let Some(link) = open.last_mut() {
                    link.span.content.end = link.span.content.end.max(range.end);
                }
                continue;
            }
        };
        let label = range.start + if image { 2 } else { 1 };
        open.push(Link {
            span: Span {
                content: label..label,
                outer: range.clone(),
            },
            image,
            link_type,
        });
    }
    links
}

/// Whether markup around `selection` would be written into something that shows it as it stands,
/// or would cut it in two: inline code, HTML, a footnote reference, an entity, the part of a link
/// or an image that is not its label, or a divider. `marker` is what is being written, `[` for a
/// link.
fn breaks_a_span(text: &str, events: &Events, selection: &Range<usize>, marker: &str) -> bool {
    let cuts = |span: &Range<usize>| touches(selection, span) && !encloses(selection, span);
    let breaks_a_link = links(events).iter().any(|link| {
        // A link that is taken apart is not written into.
        let taken_apart = marker == "[" && !link.image && link.link_type == LinkType::Inline;
        let autolink = matches!(link.link_type, LinkType::Autolink | LinkType::Email);
        !taken_apart
            && cuts(&link.span.outer)
            && (autolink || !encloses(&link.span.content, selection))
    });
    breaks_a_link
        || events.iter().any(|(event, range)| match event {
            // The marker of code is what takes code off.
            Event::Code(_) => marker != "`" && cuts(range),
            Event::InlineHtml(_) | Event::FootnoteReference(_) => cuts(range),
            Event::Text(shown) => {
                cuts(range)
                    && text.get(range.clone()).is_some_and(|source| {
                        // An entity shows as something other than how it is written.
                        source.starts_with('&') && source.ends_with(';') && source != shown.as_ref()
                    })
            }
            Event::Start(Tag::HtmlBlock) | Event::Rule => {
                on_the_lines_of(text, selection, &without_line_break(text, range))
            }
            _ => false,
        })
}

/// The `range` of a block that takes no formatting on the line after it: the range of most takes
/// in the line break.
fn without_line_break(text: &str, range: &Range<usize>) -> Range<usize> {
    let end = text
        .get(..range.end)
        .map_or(range.end, |through| through.trim_end_matches('\n').len());
    range.start..end
}

/// Whether the selection is on any line of the block at `range`. The indentation in front of a
/// block is part of it.
fn on_the_lines_of(text: &str, selection: &Range<usize>, range: &Range<usize>) -> bool {
    let start = text
        .get(..range.start)
        .and_then(|before| before.rfind('\n'))
        .map_or(0, |line_break| line_break + 1);
    if selection.is_empty() {
        start <= selection.start && selection.start <= range.end
    } else {
        selection.start < range.end && start < selection.end
    }
}

/// Whether the selection is on a reference link or an autolink. Neither has a URL of its own to
/// take off, and a second link written into one would garble it.
fn on_a_fixed_link(events: &Events, selection: &Range<usize>) -> bool {
    events.iter().any(|(event, range)| {
        matches!(
            event,
            Event::Start(Tag::Link {
                link_type: LinkType::Reference
                    | LinkType::ReferenceUnknown
                    | LinkType::Collapsed
                    | LinkType::CollapsedUnknown
                    | LinkType::Autolink
                    | LinkType::Email,
                ..
            })
        ) && touches(selection, range)
    })
}

/// Whether the selection shares text with `span`; a cursor has to be strictly inside it.
fn touches(selection: &Range<usize>, span: &Range<usize>) -> bool {
    if selection.is_empty() {
        span.start < selection.start && selection.start < span.end
    } else {
        selection.start < span.end && span.start < selection.end
    }
}

fn encloses(outer: &Range<usize>, inner: &Range<usize>) -> bool {
    outer.start <= inner.start && inner.end <= outer.end
}

/// The underline of the heading at `range`, from the line break before it, if it has one.
fn underline(text: &str, range: &Range<usize>) -> Option<Range<usize>> {
    let heading = text.get(range.clone())?.trim_end_matches('\n');
    // Only an underlined heading takes more than one line.
    let line_break = heading.rfind('\n')?;
    Some(range.start + line_break..range.start + heading.len())
}

/// Where each underlined heading of `text` starts, and its underline.
fn underlined_headings(text: &str, events: &Events) -> Vec<(usize, Range<usize>)> {
    events
        .iter()
        .filter_map(|(event, range)| {
            if !matches!(event, Event::Start(Tag::Heading { .. })) {
                return None;
            }
            Some((range.start, underline(text, range)?))
        })
        .collect()
}

/// Where each line starts that the renderer shows nothing of, so that no event covers it: a link
/// definition, or the kind of an alert. Anything written on one would break it.
fn silent_lines(text: &str, events: &Events) -> Vec<usize> {
    let mut covered: Vec<Range<usize>> = Vec::new();
    for (event, range) in events {
        // What holds blocks covers their lines whether or not any of them is shown.
        let holds_blocks = matches!(
            event,
            Event::Start(
                Tag::List(_) | Tag::Item | Tag::BlockQuote(_) | Tag::FootnoteDefinition(_)
            ) | Event::End(_)
        );
        if holds_blocks {
            continue;
        }
        match covered.last_mut() {
            Some(previous) if range.start <= previous.end => {
                previous.end = previous.end.max(range.end);
            }
            _ => covered.push(range.clone()),
        }
    }
    let footnotes = footnote_starts(events);
    let mut silent = Vec::new();
    let mut next = 0;
    let mut line_start = 0;
    for line in text.split('\n') {
        let line_end = line_start + line.len();
        let content = line_start + prefix_length(line, line_start, &footnotes);
        while covered.get(next).is_some_and(|range| range.end <= content) {
            next += 1;
        }
        let has_text = text
            .get(content..line_end)
            .is_some_and(|rest| !rest.trim().is_empty());
        if has_text
            && covered
                .get(next)
                .is_none_or(|range| range.start >= line_end)
        {
            silent.push(line_start);
        }
        line_start = line_end + 1;
    }
    silent
}

/// Whether the selection is a cursor on a line that takes no markup. A selection of such lines has
/// nothing to wrap, which is found out from its segments.
fn cursor_on_a_silent_line(text: &str, events: &Events, selection: &Range<usize>) -> bool {
    selection.is_empty()
        && text.get(..selection.start).is_some_and(|before| {
            let line_start = before.rfind('\n').map_or(0, |line_break| line_break + 1);
            silent_lines(text, events)
                .binary_search(&line_start)
                .is_ok()
        })
}

/// Whether the whole of `selection` lies in the content of one table cell.
fn lies_in_a_cell(text: &str, events: &Events, selection: &Range<usize>) -> bool {
    events.iter().any(|(event, cell)| {
        matches!(event, Event::Start(Tag::TableCell))
            && cell.start <= selection.start
            && selection.end <= cell.end
            // A row short of cells is given empty ones that are nowhere between two pipes.
            && (!cell.is_empty()
                || (text.get(..cell.start).is_some_and(|before| before.ends_with('|'))
                    && text.get(cell.start..).is_some_and(|after| after.starts_with('|'))))
    })
}

/// Whether writing markup over `selection` would break what it is on. Code takes none at all, a
/// table only where `within_a_cell`, and the underline of a heading is not text.
fn breaks_a_block(
    text: &str,
    events: &Events,
    selection: &Range<usize>,
    within_a_cell: bool,
) -> bool {
    events.iter().any(|(event, range)| match event {
        Event::Start(Tag::CodeBlock(_)) => on_the_lines_of(text, selection, range),
        Event::Start(Tag::Table(_)) if !within_a_cell => {
            on_the_lines_of(text, selection, &without_line_break(text, range))
        }
        Event::Start(Tag::Heading { .. }) => underline(text, range).is_some_and(|underline| {
            underline.start < selection.start && selection.end <= underline.end
        }),
        _ => false,
    })
}

/// Wraps the selection in `marker`, or unwraps what it is part of when that is already formatted.
fn toggle_wrap(
    text: &str,
    reading: &Reading,
    selection: &Range<usize>,
    marker: &str,
) -> Option<FormatEdit> {
    let events = &reading.events;
    let within_a_cell = lies_in_a_cell(text, events, selection);
    if breaks_a_block(text, events, selection, within_a_cell) {
        return None;
    }
    let mut touching = spans(text, events, marker);
    touching.retain(|span| touches(selection, &span.outer));
    if selection.is_empty() {
        return if touching.is_empty() {
            insert_pair(text, events, selection.start, marker)
        } else {
            Some(unwrap_spans(selection, &touching))
        };
    }

    let segments = segments(text, events, selection);
    if segments.is_empty() {
        return None;
    }
    let covered = |segment: &Range<usize>| {
        text.get(segment.clone()).is_some_and(|part| {
            part.char_indices()
                .filter(|(_, character)| !character.is_whitespace())
                .all(|(offset, _)| {
                    let at = segment.start + offset;
                    touching.iter().any(|span| span.outer.contains(&at))
                })
        })
    };
    let reaches_into_a_span = touching.iter().any(|span| {
        !segments
            .iter()
            .any(|segment| encloses(segment, &span.outer))
    });
    if reaches_into_a_span || segments.iter().all(covered) {
        return Some(unwrap_spans(selection, &touching));
    }

    // Only now is a marker going to be written. A backslash escapes nothing inside code, so the
    // closing backtick of code is safe.
    if breaks_a_span(text, events, selection, marker)
        || segments.iter().any(|segment| {
            would_be_escaped(text, segment.start)
                || (marker != "`" && would_be_escaped(text, segment.end))
        })
    {
        return None;
    }

    let mut edits = Vec::new();
    let mut contents = Vec::new();
    for segment in segments {
        if let Some(span) = touching.iter().find(|span| span.outer == segment) {
            contents.push(span.content.clone());
            continue;
        }
        let removals = touching
            .iter()
            .filter(|span| encloses(&segment, &span.outer))
            .flat_map(marker_removals)
            .collect::<Vec<_>>();
        let (opening, closing) = if marker == "`" {
            // The backticks of the spans being taken into this one are gone by then.
            code_delimiters(&without(text, &segment, &removals))
        } else {
            let marker = delimiter(text, &segment, marker);
            (marker.to_string(), marker.to_string())
        };
        edits.push((segment.start..segment.start, opening));
        edits.extend(removals);
        edits.push((segment.end..segment.end, closing));
        contents.push(segment);
    }
    edits.sort_by_key(|(range, _)| (range.start, range.end));
    let first = contents
        .first()
        .map_or(selection.start, |range| range.start);
    let last = contents.last().map_or(selection.end, |range| range.end);
    Some(FormatEdit {
        selection: shifted(first, &edits, true)..shifted(last, &edits, false),
        edits: merged(text, edits),
    })
}

/// Writes a pair of markers at `cursor`, with the cursor left between them.
fn insert_pair(text: &str, events: &Events, cursor: usize, marker: &str) -> Option<FormatEdit> {
    let cursor = writable_cursor(text, events, cursor, marker)?;
    let marker = delimiter(text, &cursor, marker);
    let pair = marker.repeat(2);
    // Next to such characters, which of them belong to the pair cannot be told.
    let character = marker.chars().next()?;
    if run_before(text, cursor.start, character) != run_after(text, cursor.end, character) {
        return None;
    }
    // Until something is typed between them, some pairs open a code block on the lines below.
    let (before, after) = (text.get(..cursor.start)?, text.get(cursor.end..)?);
    let line_start = before.rfind('\n').map_or(0, |line_break| line_break + 1);
    let line = before.get(line_start..)?;
    let prefix = prefix_length(line, line_start, &footnote_starts(events));
    let starts_the_line = line.get(prefix..)?.trim().is_empty();
    let opening = pair.clone() + after.split('\n').next().unwrap_or_default();
    if starts_the_line && (opening.starts_with("~~~") || opening.starts_with("```")) {
        return None;
    }
    let between = cursor.start + pair.len() / 2;
    Some(FormatEdit {
        edits: vec![(cursor, pair)],
        selection: between..between,
    })
}

/// Where markup asked for at `cursor` can be written, if it can: after the prefix of the line, for
/// a cursor inside that.
fn writable_cursor(
    text: &str,
    events: &Events,
    cursor: usize,
    marker: &str,
) -> Option<Range<usize>> {
    if cursor_on_a_silent_line(text, events, &(cursor..cursor)) {
        return None;
    }
    let line_start = text
        .get(..cursor)?
        .rfind('\n')
        .map_or(0, |line_break| line_break + 1);
    let line = text.get(line_start..)?.split('\n').next()?;
    let prefix = prefix_length(line, line_start, &footnote_starts(events));
    let at = cursor.max(line_start + prefix);
    let cursor = at..at;
    (!breaks_a_span(text, events, &cursor, marker) && !would_be_escaped(text, at)).then_some(cursor)
}

fn marker_removals(span: &Span) -> [(Range<usize>, String); 2] {
    [
        (span.outer.start..span.content.start, String::new()),
        (span.content.end..span.outer.end, String::new()),
    ]
}

/// The `segment` of `text` with the `removals`, in ascending order, taken out.
fn without(text: &str, segment: &Range<usize>, removals: &[(Range<usize>, String)]) -> String {
    let mut kept = String::with_capacity(segment.len());
    let mut kept_from = segment.start;
    for (removed, _) in removals {
        kept.push_str(text.get(kept_from..removed.start).unwrap_or_default());
        kept_from = removed.end;
    }
    kept.push_str(text.get(kept_from..segment.end).unwrap_or_default());
    kept
}

/// Takes the markers off `spans`, keeping what is left of the selection selected.
fn unwrap_spans(selection: &Range<usize>, spans: &[Span]) -> FormatEdit {
    let mut edits = spans.iter().flat_map(marker_removals).collect::<Vec<_>>();
    edits.sort_by_key(|(range, _)| (range.start, range.end));
    FormatEdit {
        selection: shifted(selection.start, &edits, false)..shifted(selection.end, &edits, false),
        edits,
    }
}

/// Where `offset` of the original text is once `edits` are applied. Text written right at it ends
/// up in front of it only when `after_insertions` is set.
fn shifted(offset: usize, edits: &[(Range<usize>, String)], after_insertions: bool) -> usize {
    let mut inserted = 0;
    let mut removed = 0;
    for (range, replacement) in edits {
        if range.start < offset || (after_insertions && range.start == offset) {
            inserted += replacement.len();
            removed += range.end.min(offset) - range.start;
        }
    }
    offset + inserted - removed
}

/// Joins edits that meet and drops those that would change nothing.
fn merged(text: &str, edits: Vec<(Range<usize>, String)>) -> Vec<(Range<usize>, String)> {
    let mut merged: Vec<(Range<usize>, String)> = Vec::with_capacity(edits.len());
    for (range, replacement) in edits {
        match merged.last_mut() {
            Some((previous, joined)) if range.start <= previous.end => {
                previous.end = previous.end.max(range.end);
                joined.push_str(&replacement);
            }
            _ => merged.push((range, replacement)),
        }
    }
    merged.retain(|(range, replacement)| text.get(range.clone()) != Some(replacement.as_str()));
    merged
}

/// Whether a marker written at `offset` would be escaped by the backslash in front of it.
fn would_be_escaped(text: &str, offset: usize) -> bool {
    text.get(..offset)
        .is_some_and(|before| (before.len() - before.trim_end_matches('\\').len()) % 2 == 1)
}

/// Whether underscores around `range` would sit inside a word, where they are only underscores.
fn inside_a_word(text: &str, range: &Range<usize>) -> bool {
    text.get(..range.start).is_some_and(|before| {
        before
            .trim_end_matches('_')
            .ends_with(char::is_alphanumeric)
    }) || text.get(range.end..).is_some_and(|after| {
        after
            .trim_start_matches('_')
            .starts_with(char::is_alphanumeric)
    })
}

/// The marker to write around `range`: italic inside a word only works with asterisks.
fn delimiter<'a>(text: &str, range: &Range<usize>, marker: &'a str) -> &'a str {
    if marker == "_" && inside_a_word(text, range) {
        "*"
    } else {
        marker
    }
}

/// How many of `character` are right before `offset`, less one that a backslash makes text.
fn run_before(text: &str, offset: usize, character: char) -> usize {
    let before = text.get(..offset).unwrap_or_default();
    let start = before.trim_end_matches(character).len();
    (before.len() - start).saturating_sub(usize::from(would_be_escaped(text, start)))
}

/// How many of `character` are right after `offset`.
fn run_after(text: &str, offset: usize, character: char) -> usize {
    let after = text.get(offset..).unwrap_or_default();
    after.len() - after.trim_start_matches(character).len()
}

/// Removes the pair of markers right around the cursor, if there is one.
fn remove_surrounding(text: &str, cursor: &Range<usize>, marker: &str) -> Option<FormatEdit> {
    let character = marker.chars().next()?;
    let length = marker.len();
    // A doubled underscore or asterisk is bold, so a single one is only there in an odd run.
    let holds_marker = |run: usize| {
        if length == 1 {
            run % 2 == 1
        } else {
            run >= length
        }
    };
    if !holds_marker(run_before(text, cursor.start, character))
        || !holds_marker(run_after(text, cursor.end, character))
        || (character == '_' && inside_a_word(text, cursor))
    {
        return None;
    }
    let start = cursor.start - length;
    Some(FormatEdit {
        edits: vec![
            (start..cursor.start, String::new()),
            (cursor.end..cursor.end + length, String::new()),
        ],
        selection: start..start,
    })
}

/// The stretches of the selection to format: each line's text after its prefix, the lines of one
/// paragraph taken together.
fn segments(text: &str, events: &Events, selection: &Range<usize>) -> Vec<Range<usize>> {
    let mut segments: Vec<Range<usize>> = Vec::new();
    let headings = underlined_headings(text, events);
    let silent = silent_lines(text, events);
    let footnotes = footnote_starts(events);
    let mut runs_on = false;
    let mut line_start = 0;
    for line in text.split('\n') {
        let line_end = line_start + line.len();
        let prefix = prefix_length(line, line_start, &footnotes);
        let start = selection.start.max(line_start + prefix);
        let part = text.get(start..selection.end.min(line_end)).filter(|part| {
            !part.trim().is_empty()
                && !is_underline(&headings, line_start)
                && silent.binary_search(&line_start).is_err()
        });
        if let Some(part) = part {
            let part_start = start + (part.len() - part.trim_start().len());
            let part_end = part_start + part.trim().len();
            match segments.last_mut() {
                Some(previous) if runs_on && prefix == 0 => previous.end = part_end,
                _ => segments.push(part_start..part_end),
            }
        }
        let heading = matches!(parse_prefix(line).kind, Some(LinePrefix::Heading(_)));
        runs_on = part.is_some() && !heading;
        line_start = line_end + 1;
    }
    segments
}

/// Whether the line starting at `line_start` is the underline of one of `headings`.
fn is_underline(headings: &[(usize, Range<usize>)], line_start: usize) -> bool {
    headings
        .binary_search_by_key(&line_start, |(_, underline)| underline.start + 1)
        .is_ok()
}

/// Where the label of each footnote definition starts.
fn footnote_starts(events: &Events) -> Vec<usize> {
    events
        .iter()
        .filter(|(event, _)| matches!(event, Event::Start(Tag::FootnoteDefinition(_))))
        .map(|(_, range)| range.start)
        .collect()
}

/// How much of `line`, which starts at `line_start`, is block syntax: quote and list markers,
/// heading hashes, and the label of one of `footnotes`.
fn prefix_length(line: &str, line_start: usize, footnotes: &[usize]) -> usize {
    let mut length = 0;
    while let Some(rest) = line.get(length..) {
        let prefix = parse_prefix(rest);
        if prefix.kind.is_some() {
            length += prefix.indent + prefix.marker;
            continue;
        }
        let label = length + prefix.indent;
        let label_end = footnotes
            .binary_search(&(line_start + label))
            .ok()
            .and_then(|_| Some(label + line.get(label..)?.find("]:")? + "]:".len()));
        let Some(end) = label_end else {
            break;
        };
        let after = line.get(end..).unwrap_or_default();
        length = line.len() - after.trim_start_matches([' ', '\t']).len();
    }
    length
}

fn trimmed_selection(selected: &str, selection: Range<usize>) -> Range<usize> {
    let trimmed = selected.trim();
    if trimmed.is_empty() {
        return selection.start..selection.start;
    }
    let start = selection.start + (selected.len() - selected.trim_start().len());
    start..start + trimmed.len()
}

/// Turns the selection into a link with its URL selected, or takes apart the links it is part of.
fn toggle_link(text: &str, reading: &Reading, selection: &Range<usize>) -> Option<FormatEdit> {
    let events = &reading.events;
    let within_a_cell = lies_in_a_cell(text, events, selection);
    if breaks_a_block(text, events, selection, within_a_cell) || on_a_fixed_link(events, selection)
    {
        return None;
    }
    let mut touching = links(events)
        .into_iter()
        .filter(|link| !link.image && link.link_type == LinkType::Inline)
        .map(|link| link.span)
        .filter(|link| touches(selection, &link.outer))
        .collect::<Vec<_>>();
    touching.sort_by_key(|link| link.outer.start);
    if let (Some(first), Some(last)) = (touching.first(), touching.last()) {
        let labels = first.content.start..last.content.end;
        return Some(unwrap_spans(&labels, &touching));
    }

    const PLACEHOLDER_URL: &str = "url";
    if selection.is_empty() {
        let cursor = writable_cursor(text, events, selection.start, "[")?;
        let opening = "[text](";
        let url_start = cursor.start + opening.len();
        return Some(FormatEdit {
            edits: vec![(cursor, format!("{opening}{PLACEHOLDER_URL})"))],
            selection: url_start..url_start + PLACEHOLDER_URL.len(),
        });
    }
    let segments = segments(text, events, selection);
    let first_end = segments.first()?.end;
    if segments
        .iter()
        .any(|segment| would_be_escaped(text, segment.start) || would_be_escaped(text, segment.end))
        || breaks_a_span(text, events, selection, "[")
    {
        return None;
    }
    let mut edits = Vec::new();
    let code = spans(text, events, "`");
    for segment in &segments {
        edits.push((segment.start..segment.start, "[".to_string()));
        edits.extend(
            unpaired_brackets(text, segment, &code)
                .into_iter()
                .map(|at| (at..at, "\\".to_string())),
        );
        edits.push((segment.end..segment.end, format!("]({PLACEHOLDER_URL})")));
    }
    let url_start = shifted(first_end, &edits, false) + "](".len();
    Some(FormatEdit {
        edits,
        selection: url_start..url_start + PLACEHOLDER_URL.len(),
    })
}

/// Where the brackets without a partner are, which would end a link's label early. `code` is the
/// inline code of `text`, in order.
fn unpaired_brackets(text: &str, segment: &Range<usize>, code: &[Span]) -> Vec<usize> {
    let mut next_code = code.partition_point(|span| span.outer.end <= segment.start);
    let mut opened = Vec::new();
    let mut unpaired = Vec::new();
    let mut escaped = false;
    for (offset, character) in text.get(segment.clone()).unwrap_or_default().char_indices() {
        let at = segment.start + offset;
        while code.get(next_code).is_some_and(|span| span.outer.end <= at) {
            next_code += 1;
        }
        // Inside code a bracket does nothing, and a backslash would show.
        if escaped
            || code
                .get(next_code)
                .is_some_and(|span| span.outer.contains(&at))
        {
            escaped = false;
            continue;
        }
        match character {
            '\\' => escaped = true,
            '[' => opened.push(at),
            ']' => {
                if opened.pop().is_none() {
                    unpaired.push(at);
                }
            }
            _ => {}
        }
    }
    unpaired.extend(opened);
    unpaired.sort_unstable();
    unpaired
}

/// The lines that `selection` is on, from the start of the first to the end of the last.
pub(crate) fn selected_lines(text: &str, selection: &Range<usize>) -> Range<usize> {
    let line_start = |offset: usize| {
        text.get(..offset)
            .and_then(|before| before.rfind('\n'))
            .map_or(0, |line_break| line_break + 1)
    };
    let start = line_start(selection.start);
    // A selection that stops at the very start of a line has not selected that line.
    let last = if selection.end > start && line_start(selection.end) == selection.end {
        selection.end - 1
    } else {
        selection.end
    };
    start..line_end(text, last)
}

/// Where the line that `offset` is on ends.
fn line_end(text: &str, offset: usize) -> usize {
    text.get(offset..)
        .and_then(|after| after.find('\n'))
        .map_or(text.len(), |line_break| offset + line_break)
}

/// Puts `prefix` on every selected line, replacing whatever prefix it had; when all of them already
/// have it, takes it off again.
fn set_line_prefix(
    text: &str,
    reading: &Reading,
    selection: &Range<usize>,
    prefix: LinePrefix,
) -> Option<FormatEdit> {
    let events = &reading.events;
    // A prefix is written at the start of a line, so it is the whole lines that have to take it.
    let touched = selected_lines(text, selection);
    let selected = text.get(touched.clone())?;
    if breaks_a_block(text, events, &touched, !selected.contains(['|', '\n'])) {
        return None;
    }
    let mut lines = Vec::new();
    let mut line_start = touched.start;
    for line in selected.split('\n') {
        lines.push((line_start, line));
        line_start += line.len() + 1;
    }
    // The underline of a heading is never given a prefix, and few make sense on a divider.
    let headings = underlined_headings(text, events);
    let dividers = dividers_left_alone(text, events, prefix);
    lines.retain(|(line_start, _)| {
        !is_underline(&headings, *line_start) && dividers.binary_search(line_start).is_err()
    });
    // Blank lines take no prefix, except where one is all there is, or inside a quote, which a
    // bare blank line would cut in two.
    if selected.contains('\n') && prefix != LinePrefix::Quote {
        lines.retain(|(_, line)| !is_blank(line, prefix.is_list()));
    }

    let items = list_items(text, events);
    let (continuations, lazy) = lines_running_on(text, &items);
    if prefix.is_list() {
        // The rest of an item's text takes no marker: it goes where its item's marker goes.
        lines.retain(|(line_start, _)| continuations.binary_search(line_start).is_err());
    }
    let mut unmarkable = silent_lines(text, events);
    unmarkable.extend(
        footnote_starts(events)
            .into_iter()
            .map(|start| selected_lines(text, &(start..start)).start),
    );
    unmarkable.sort_unstable();
    let mut shown = lines
        .iter()
        .filter(|(line_start, _)| {
            unmarkable.binary_search(line_start).is_err()
                && !(prefix.is_list() && lazy.binary_search(line_start).is_ok())
        })
        .peekable();
    let remove = prefix != LinePrefix::Body
        && shown.peek().is_some()
        && shown.all(|(_, line)| prefix_to_replace(line, prefix).kind == Some(prefix));
    let target = if remove { LinePrefix::Body } else { prefix };
    // A prefix can come off a definition, but one is never put on it.
    if remove {
        lines.retain(|(_, line)| prefix_to_replace(line, prefix).kind == Some(prefix));
    } else if target != LinePrefix::Body {
        lines.retain(|(line_start, _)| unmarkable.binary_search(line_start).is_err());
    }

    // The items that go on into the selected lines keep them.
    let kept_until = items
        .iter()
        .take_while(|item| item.start < touched.start)
        .map(|item| item.end)
        .max()
        .unwrap_or(0);
    let mut nesting = Nesting::default();
    let mut moved = Vec::new();
    // The lines that need nothing done to their indentation, or are going away.
    let mut settled = Vec::new();
    let mut edits = Vec::new();
    let mut changes = Vec::with_capacity(lines.len());
    for &(start, line) in &lines {
        let existing = prefix_to_replace(line, prefix);
        let indent_start = start + existing.quoted;
        let marker_start = indent_start + existing.indent;
        let marker_end = marker_start + existing.marker;
        let old_indent = text.get(indent_start..marker_start)?;
        let old_marker = text.get(marker_start..marker_end)?;
        let column = column_after(0, old_indent);
        // The item that starts on this line, the outermost one when several do.
        let item = items
            .get(items.partition_point(|item| item.start < start))
            .filter(|item| item.start <= start + line.len());
        let listed = existing.kind.is_some_and(LinePrefix::is_list);

        let mut indent = column;
        let mut number = 1;
        if prefix.is_list() || listed {
            (indent, number) = nesting.place(start, column, item);
        }
        if matches!(target, LinePrefix::Heading(_)) && start >= kept_until {
            // An indented heading would read as code.
            indent = 0;
        }
        let marker = match target {
            LinePrefix::Body => String::new(),
            LinePrefix::Heading(level) => format!("{} ", "#".repeat(usize::from(level))),
            LinePrefix::Bullet => "- ".to_string(),
            LinePrefix::Numbered => format!("{number}. "),
            // A task keeps its own marker, and with it whether it is done.
            LinePrefix::Task if existing.kind == Some(LinePrefix::Task) => old_marker.to_string(),
            LinePrefix::Task => "- [ ] ".to_string(),
            LinePrefix::Quote => "> ".to_string(),
        };
        if prefix.is_list() || listed {
            let width = match target {
                LinePrefix::Bullet | LinePrefix::Task => 2,
                LinePrefix::Numbered => marker.len(),
                _ => 0,
            };
            nesting.enter(Level {
                column,
                content: content_column(old_indent, old_marker),
                end: item.map(|item| item.end),
                inner_indent: indent + width,
                children: 0,
            });
        }
        let (replaced, new_indent) = if indent == column {
            (marker_start..marker_end, None)
        } else {
            (indent_start..marker_end, Some(" ".repeat(indent)))
        };
        if let Some(item) = item
            && listed
        {
            moved.push(MovedItem {
                marker_line: start,
                end: item.end,
                quotes: text
                    .get(start..indent_start)
                    .map_or(0, |quoted| quoted.matches('>').count()),
                from: content_column(old_indent, old_marker),
                to: if target.is_list() {
                    content_column(new_indent.as_deref().unwrap_or(old_indent), &marker)
                } else {
                    indent
                },
            });
        } else if matches!(target, LinePrefix::Heading(_)) {
            settled.push(start);
        }
        let replacement = new_indent.unwrap_or_default() + &marker;
        if text.get(replaced.clone()) != Some(replacement.as_str()) {
            edits.push((replaced, replacement));
        }

        let rest = line.get(marker_end - start..)?;
        changes.push(LineChange {
            start,
            quotes: match target {
                LinePrefix::Quote => 1,
                _ => parse_quotes(line.get(..existing.quoted)?),
            },
            was_item: listed && item.is_some(),
            was_heading: matches!(existing.kind, Some(LinePrefix::Heading(_))),
            was_quoted: existing.kind == Some(LinePrefix::Quote) && target == LinePrefix::Body,
            is_text: !rest.trim().is_empty() && parse_prefix(rest).kind.is_none(),
        });
    }

    for (heading_start, underline) in headings {
        let first = changes.partition_point(|change| line_end(text, change.start) < heading_start);
        let on_heading = changes
            .get_mut(first)
            .filter(|change| change.start <= underline.start);
        let Some(change) = on_heading else {
            continue;
        };
        if !remove {
            // A new marker takes the place of an underlined heading, underline and all.
            settled.push(underline.start + 1);
            change.was_heading = true;
            edits.push((underline, String::new()));
        } else if prefix == LinePrefix::Quote {
            // Unquoted along with its title, or the two would be a paragraph and a quote.
            let line_start = underline.start + 1;
            if let Some(line) = text.get(line_start..underline.end) {
                let quote = parse_prefix(line);
                if quote.kind == Some(LinePrefix::Quote) {
                    edits.push((
                        line_start..line_start + quote.indent + quote.marker,
                        String::new(),
                    ));
                }
            }
        }
    }
    settled.sort_unstable();
    edits.extend(move_with_their_items(text, &moved, &settled));

    let blanks = BlankLines {
        text,
        leaves: &reading.leaves,
        items: &items,
        changes: &changes,
        target,
    };
    let (above, below) = blanks.needed();
    // Above whatever is written at the start of the same line.
    edits.splice(0..0, above);
    edits.sort_by_key(|(range, _)| (range.start, range.end));
    // Text that only looks like a marker is both taken off and moved along with its item.
    let overlaps = edits
        .iter()
        .zip(edits.iter().skip(1))
        .any(|((range, _), (next, _))| next.start < range.end);
    if overlaps {
        return None;
    }
    // A cursor next to a prefix follows it, but not to the line below.
    let follow = |offset: usize| {
        // On a blank line it goes to where the text will be, past the indentation.
        let offset = match lines.as_slice() {
            [(start, line)] if selection.is_empty() && is_blank(line, true) => {
                let existing = prefix_to_replace(line, prefix);
                offset.max(start + existing.quoted + existing.indent)
            }
            _ => offset,
        };
        let lines_below = below
            .iter()
            .take_while(|(range, _)| range.start < offset)
            .map(|(_, blank)| blank.len())
            .sum::<usize>();
        shifted(offset, &edits, true) + lines_below
    };
    let selection = follow(selection.start)..follow(selection.end);
    edits.extend(below);
    edits.sort_by_key(|(range, _)| (range.start, range.end));
    Some(FormatEdit {
        edits: merged(text, edits),
        selection,
    })
}

/// Whether `line` has nothing on it, or only quote markers when those are to be looked past.
fn is_blank(line: &str, in_quotes: bool) -> bool {
    line.trim_start_matches(|character: char| {
        character.is_whitespace() || (in_quotes && character == '>')
    })
    .is_empty()
}

/// Where each line starts that is a divider `prefix` has nothing to do on: a marker in front of one
/// is read as part of it, or as the text of something else.
fn dividers_left_alone(text: &str, events: &Events, prefix: LinePrefix) -> Vec<usize> {
    events
        .iter()
        .filter(|(event, _)| matches!(event, Event::Rule))
        .filter_map(|(_, range)| {
            let line_start = selected_lines(text, &(range.start..range.start)).start;
            let before = text.get(line_start..range.start)?;
            let left_alone = match prefix {
                LinePrefix::Quote => false,
                LinePrefix::Heading(_) => true,
                LinePrefix::Body => is_blank(before, false),
                _ => is_blank(before, true),
            };
            left_alone.then_some(line_start)
        })
        .collect()
}

/// The list items that the lines being changed are in, the innermost last.
#[derive(Default)]
struct Nesting {
    levels: Vec<Level>,
    /// How many of the lines are in none of them.
    outermost: usize,
}

struct Level {
    column: usize,
    /// The column its text started at.
    content: usize,
    /// Where the item ended, for a line that was one.
    end: Option<usize>,
    /// The indentation that puts a line inside of it now.
    inner_indent: usize,
    children: usize,
}

impl Nesting {
    /// The indentation of the line at `start`, which was at `column`, and its number among those
    /// next to it.
    fn place(
        &mut self,
        start: usize,
        column: usize,
        item: Option<&Range<usize>>,
    ) -> (usize, usize) {
        while self.levels.last().is_some_and(|level| {
            let inside = match (level.end, item) {
                (Some(end), Some(_)) => start < end,
                (Some(_), None) => column >= level.content,
                (None, _) => column > level.column,
            };
            !inside
        }) {
            self.levels.pop();
        }
        match self.levels.last_mut() {
            Some(parent) => {
                parent.children += 1;
                (parent.inner_indent, parent.children)
            }
            None => {
                self.outermost += 1;
                (column, self.outermost)
            }
        }
    }

    fn enter(&mut self, level: Level) {
        self.levels.push(level);
    }
}

/// What a command does to one line.
struct LineChange {
    start: usize,
    /// How many quotes it is in afterwards.
    quotes: usize,
    was_item: bool,
    was_heading: bool,
    /// Whether it was in a quote that it is not in afterwards.
    was_quoted: bool,
    /// Whether anything follows the marker, and no other marker does.
    is_text: bool,
}

/// Finds where a blank line has to go in: a line that is no longer a heading, an item or a quote
/// would run together with the text next to it.
struct BlankLines<'a> {
    text: &'a str,
    leaves: &'a [Leaf],
    items: &'a [Range<usize>],
    /// In the order of the lines.
    changes: &'a [LineChange],
    target: LinePrefix,
}

impl BlankLines<'_> {
    /// The blank lines to go in above a changed line, and those to go in below one.
    fn needed(&self) -> (Vec<(Range<usize>, String)>, Vec<(Range<usize>, String)>) {
        let mut above = Vec::new();
        let mut below: Vec<(Range<usize>, String)> = Vec::new();
        if matches!(self.target, LinePrefix::Heading(_)) {
            return (above, below);
        }
        for change in self.changes {
            let separated = below
                .last()
                .is_some_and(|(range, _)| range.start + 1 == change.start);
            if !separated && let Some(blank) = self.above(change) {
                above.push((change.start..change.start, blank + "\n"));
            }
            if let Some((end, blank)) = self.below(change) {
                below.push((end..end, "\n".to_string() + &blank));
            }
        }
        (above, below)
    }

    /// Whether the line is only text from now on.
    fn becomes_text(&self, change: &LineChange) -> bool {
        let stops_being_an_item = change.was_item && !self.target.is_list();
        change.is_text && (change.was_heading || change.was_quoted || stops_being_an_item)
    }

    fn below(&self, change: &LineChange) -> Option<(usize, String)> {
        if !self.becomes_text(change) {
            return None;
        }
        let first = self
            .leaves
            .partition_point(|leaf| leaf.range.start < change.start);
        let leaf = self.leaves.get(first)?;
        let line = change.start..line_end(self.text, change.start);
        if leaf.kind != LeafKind::Text || leaf.range.start > line.end {
            return None;
        }
        // The heading of an item that is no longer one is still a heading.
        if leaf.heading.is_some() && !change.was_heading {
            return None;
        }
        let mut end = line_end(self.text, leaf.range.end);
        if let Some(underline) = leaf
            .heading
            .and_then(|_| underline(self.text, &(leaf.range.start..line_end(self.text, end + 1))))
            .filter(|_| self.is_underlined(leaf))
        {
            end = underline.end;
        }
        let next = self.text.get(end + 1..line_end(self.text, end + 1))?;
        if is_blank(next, true) {
            return None;
        }
        let next_change = self.change_at(end + 1);
        let kept_apart = match next_change {
            Some(_) if self.target.is_list() => true,
            Some(next) => {
                (change.was_quoted && next.was_quoted)
                    || (change.was_item
                        && next.was_item
                        && !change.was_heading
                        && !next.was_heading)
            }
            None => self.interrupts(end + 1, next),
        };
        if kept_apart {
            return None;
        }
        let quotes = next_change.map_or_else(|| parse_quotes(next), |next| next.quotes);
        Some((end, self.blank(change, quotes)))
    }

    fn above(&self, change: &LineChange) -> Option<String> {
        let line = self
            .text
            .get(change.start..line_end(self.text, change.start))?;
        // An empty item cannot start right below a paragraph: its marker would be text, or the
        // underline of a heading.
        let starts_empty = matches!(self.target, LinePrefix::Bullet | LinePrefix::Numbered)
            && !change.was_item
            && is_blank(line, true);
        if !starts_empty && (self.target.is_list() || !self.becomes_text(change)) {
            return None;
        }
        let before = change.start.checked_sub(1)?;
        let previous_start = selected_lines(self.text, &(before..before)).start;
        let previous = self
            .leaves
            .partition_point(|leaf| leaf.range.start < change.start)
            .checked_sub(1)
            .and_then(|index| self.leaves.get(index))?;
        let runs_on = matches!(previous.kind, LeafKind::Text | LeafKind::Cell)
            && previous.heading.is_none()
            && (previous_start..=before).contains(&previous.range.end);
        if !runs_on || (starts_empty && !previous.items.is_empty()) {
            return None;
        }
        // Items whose markers go together become the lines of one paragraph.
        let title = previous.range.start..previous.range.start;
        let title = self.change_at(selected_lines(self.text, &title).start);
        if change.was_item && title.is_some_and(|previous| previous.was_item) {
            return None;
        }
        let previous_line = self.text.get(previous_start..before)?;
        let quotes = self
            .change_at(previous_start)
            .map_or_else(|| parse_quotes(previous_line), |previous| previous.quotes);
        // The marker of a quote starts something new by itself.
        if quotes < change.quotes {
            return None;
        }
        Some(self.blank(change, change.quotes))
    }

    /// A line with nothing on it but the quote markers that `change` and a line in `quotes` share.
    fn blank(&self, change: &LineChange, quotes: usize) -> String {
        let shared = quotes.min(change.quotes);
        if self.target == LinePrefix::Quote {
            return ">".repeat(shared);
        }
        self.text
            .get(change.start..)
            .and_then(|line| line.get(..quoted_length(line, shared)?))
            .unwrap_or_default()
            .trim_end()
            .to_string()
    }

    fn change_at(&self, line_start: usize) -> Option<&LineChange> {
        self.changes
            .binary_search_by_key(&line_start, |change| change.start)
            .ok()
            .and_then(|index| self.changes.get(index))
    }

    fn is_underlined(&self, leaf: &Leaf) -> bool {
        let title = self.text.get(selected_lines(
            self.text,
            &(leaf.range.start..leaf.range.start),
        ));
        title.is_some_and(|line| {
            let prefix = prefix_length(line, 0, &[]);
            !line
                .get(..prefix)
                .is_some_and(|prefix| prefix.contains('#'))
        })
    }

    /// Whether `line` starts a list item that text above it does not take in.
    fn interrupts(&self, line_start: usize, line: &str) -> bool {
        let starts_an_item = self
            .items
            .get(self.items.partition_point(|item| item.start < line_start))
            .is_some_and(|item| item.start < line_start + line.len());
        let quoted = quoted_length(line, parse_quotes(line)).unwrap_or(0);
        let item = line.get(quoted..).unwrap_or_default().trim_start();
        let prefix = parse_prefix(item);
        let has_text = item
            .get(prefix.marker..)
            .is_some_and(|rest| !rest.trim().is_empty());
        starts_an_item
            && has_text
            && match prefix.kind {
                Some(LinePrefix::Numbered) => item.starts_with("1.") || item.starts_with("1)"),
                _ => true,
            }
    }
}

/// How many quote markers `line` starts with.
fn parse_quotes(line: &str) -> usize {
    let mut length = 0;
    let mut quotes = 0;
    while let Some(quote) = line
        .get(length..)
        .map(parse_prefix)
        .filter(|prefix| prefix.kind == Some(LinePrefix::Quote))
    {
        length += quote.indent + quote.marker;
        quotes += 1;
    }
    quotes
}

/// A list item whose marker was rewritten, and the column its other lines have to reach to be part
/// of it, before and after.
struct MovedItem {
    marker_line: usize,
    end: usize,
    /// How many quote markers its lines start with.
    quotes: usize,
    from: usize,
    to: usize,
}

/// The list items of the text, each from its marker on, in the order they start.
fn list_items(text: &str, events: &Events) -> Vec<Range<usize>> {
    events
        .iter()
        .filter(|(event, _)| matches!(event, Event::Start(Tag::Item)))
        .map(|(_, range)| marker_start(text, range.start)..range.end)
        .collect()
}

/// Where each line starts that is part of one of the `items` without having a marker of its own:
/// first those indented as part of it, then those that only run on into its text.
fn lines_running_on(text: &str, items: &[Range<usize>]) -> (Vec<usize>, Vec<usize>) {
    let mut continuations = Vec::new();
    let mut lazy = Vec::new();
    let mut waiting = items.iter().peekable();
    // The items still going on, the innermost last: end, quote markers and content column.
    let mut open: Vec<(usize, usize, usize)> = Vec::new();
    let mut line_start = 0;
    for line in text.split('\n') {
        let line_end = line_start + line.len();
        while open.last().is_some_and(|(end, _, _)| *end <= line_start) {
            open.pop();
        }
        let mut starts_an_item = false;
        while let Some(item) = waiting.next_if(|item| item.start <= line_end) {
            starts_an_item = true;
            let quotes = text
                .get(line_start..item.start)
                .map_or(0, |quoted| quoted.matches('>').count());
            let quoted = quoted_length(line, quotes).unwrap_or(0);
            let prefix = parse_prefix(text.get(item.start..line_end).unwrap_or_default());
            let marker_start = item.start + prefix.indent;
            let column = content_column(
                text.get(line_start + quoted..marker_start)
                    .unwrap_or_default(),
                text.get(marker_start..marker_start + prefix.marker)
                    .unwrap_or_default(),
            );
            open.push((item.end, quotes, column));
        }
        let is_part_of_one = || {
            open.iter().any(|(_, quotes, column)| {
                indentation(line, *quotes).is_some_and(|(quoted, indent)| {
                    column_after(0, indent) >= *column
                        && line
                            .get(quoted..)
                            .is_some_and(|rest| !rest.trim().is_empty())
                })
            })
        };
        if !starts_an_item && is_part_of_one() {
            continuations.push(line_start);
        } else if !starts_an_item && !open.is_empty() && !is_blank(line, true) {
            lazy.push(line_start);
        }
        line_start = line_end + 1;
    }
    (continuations, lazy)
}

/// The column that `text`, written from `column` on, ends at.
fn column_after(column: usize, text: &str) -> usize {
    text.chars().fold(column, |column, character| {
        if character == '\t' {
            (column / 4 + 1) * 4
        } else {
            column + 1
        }
    })
}

/// The column the rest of an item has to be indented to: past its marker and one space. The box of
/// a task is not part of the marker.
fn content_column(indent: &str, marker: &str) -> usize {
    let column = column_after(0, indent);
    match marker.find([' ', '\t']) {
        Some(space) => column_after(column, marker.get(..=space).unwrap_or(marker)),
        None if marker.is_empty() => column,
        None => column_after(column, marker) + 1,
    }
}

/// Moves what belongs to each of the `items`, which are in order, as far as its new marker moved
/// the item's content. The lines starting at `settled`, in order, are left as they are.
fn move_with_their_items(
    text: &str,
    items: &[MovedItem],
    settled: &[usize],
) -> Vec<(Range<usize>, String)> {
    let mut edits = Vec::new();
    let mut waiting = items.iter().peekable();
    let mut open: Vec<&MovedItem> = Vec::new();
    let mut line_start = 0;
    for line in text.split('\n') {
        let start = line_start;
        line_start += line.len() + 1;
        while open.last().is_some_and(|item| item.end <= start) {
            open.pop();
        }
        if let Some(item) = waiting.next_if(|item| item.marker_line == start) {
            open.push(item);
            continue;
        }
        // The innermost item whose content this line is indented as far as.
        let part_of = open.iter().rev().find_map(|item| {
            let (quoted, indent) = indentation(line, item.quotes)?;
            (column_after(0, indent) >= item.from).then_some((item, quoted, indent))
        });
        let Some((item, quoted, indent)) = part_of else {
            continue;
        };
        let blank = line.get(quoted..).is_none_or(|rest| rest.trim().is_empty());
        if blank || item.from == item.to || settled.binary_search(&start).is_ok() {
            continue;
        }
        // Only as much of the indentation as reaches the content is rewritten.
        let mut column = 0;
        let mut reaching = 0;
        for character in indent.chars() {
            if column >= item.from {
                break;
            }
            column = column_after(column, character.encode_utf8(&mut [0; 4]));
            reaching += 1;
        }
        edits.push((
            start + quoted..start + quoted + reaching,
            " ".repeat(item.to + column.saturating_sub(item.from)),
        ));
    }
    edits
}

/// Where the indentation of `line` starts, after its first `quotes` quote markers, and what it is.
fn indentation(line: &str, quotes: usize) -> Option<(usize, &str)> {
    let quoted = quoted_length(line, quotes)?;
    let rest = line.get(quoted..)?;
    let indent = rest.len() - rest.trim_start_matches([' ', '\t']).len();
    Some((quoted, rest.get(..indent)?))
}

/// The length of the first `quotes` quote markers of `line`, if it has that many.
fn quoted_length(line: &str, quotes: usize) -> Option<usize> {
    let mut length = 0;
    for _ in 0..quotes {
        let quote = parse_prefix(line.get(length..)?);
        if quote.kind != Some(LinePrefix::Quote) {
            return None;
        }
        length += quote.indent + quote.marker;
    }
    Some(length)
}

struct ExistingPrefix {
    kind: Option<LinePrefix>,
    /// Bytes of quote markers in front that stay as they are.
    quoted: usize,
    indent: usize,
    marker: usize,
}

/// The prefix of `line` that `wanted` takes the place of. A list inside a quote is a list of its
/// own: changing it leaves the quote alone.
fn prefix_to_replace(line: &str, wanted: LinePrefix) -> ExistingPrefix {
    let outer = parse_prefix(line);
    if wanted.is_list() && outer.kind == Some(LinePrefix::Quote) {
        let skipped = outer.indent + outer.marker;
        if let Some(rest) = line.get(skipped..) {
            let inner = prefix_to_replace(rest, wanted);
            return ExistingPrefix {
                quoted: skipped + inner.quoted,
                ..inner
            };
        }
    }
    outer
}

fn parse_prefix(line: &str) -> ExistingPrefix {
    let rest = line.trim_start_matches([' ', '\t']);
    let indent = line.len() - rest.len();
    let (kind, marker) = match prefix_of(rest) {
        Some((kind, marker)) => (Some(kind), marker),
        None => (None, 0),
    };
    ExistingPrefix {
        kind,
        quoted: 0,
        indent,
        marker,
    }
}

/// The kind of prefix an unindented line starts with, and its length.
fn prefix_of(line: &str) -> Option<(LinePrefix, usize)> {
    // Length of `marker` plus the space or tab that has to follow it, unless the line ends there.
    let spaced = |marker: usize| match line.get(marker..)?.chars().next() {
        None => Some(marker),
        Some(' ' | '\t') => Some(marker + 1),
        Some(_) => None,
    };

    let hashes = line.len() - line.trim_start_matches('#').len();
    if let Some(level) = u8::try_from(hashes)
        .ok()
        .filter(|level| (1..=6).contains(level))
    {
        return Some((LinePrefix::Heading(level), spaced(hashes)?));
    }
    if let Some(quoted) = line.strip_prefix('>') {
        let space = quoted.starts_with([' ', '\t']);
        return Some((LinePrefix::Quote, 1 + usize::from(space)));
    }
    if line.starts_with(['-', '*', '+']) {
        let bullet = spaced(1)?;
        let task = line.get(bullet..).is_some_and(|item| {
            ["[ ]", "[x]", "[X]"]
                .iter()
                .any(|marker| item.starts_with(marker))
        });
        return match spaced(bullet + 3).filter(|_| task) {
            Some(length) => Some((LinePrefix::Task, length)),
            None => Some((LinePrefix::Bullet, bullet)),
        };
    }
    let digits = line.len()
        - line
            .trim_start_matches(|character: char| character.is_ascii_digit())
            .len();
    if digits > 0 && line.get(digits..)?.starts_with(['.', ')']) {
        return Some((LinePrefix::Numbered, spaced(digits + 1)?));
    }
    None
}

/// `block` as it goes in at `offset`, with the blank lines that set it off from its neighbours, and
/// where it then starts.
pub(crate) fn set_off(text: &str, offset: usize, block: &str) -> (String, usize) {
    let before = text.get(..offset).unwrap_or(text);
    let after = text.get(offset..).unwrap_or_default();
    let prefix = if before.is_empty() || before.ends_with("\n\n") {
        ""
    } else if before.ends_with('\n') {
        "\n"
    } else {
        "\n\n"
    };
    let newlines_after = after
        .chars()
        .take_while(|character| character.is_whitespace())
        .filter(|character| *character == '\n')
        .count();
    let wanted_newlines: usize = if after.trim().is_empty() { 1 } else { 2 };
    let suffix = "\n".repeat(wanted_newlines.saturating_sub(newlines_after));
    (format!("{prefix}{block}{suffix}"), offset + prefix.len())
}

/// A new block of the given kind to go in at `offset`, set off from its neighbours by blank lines.
pub(crate) fn insert_block(text: &str, offset: usize, template: BlockTemplate) -> BlockInsertion {
    let (block, selection) = match template {
        BlockTemplate::Code => ("```\n\n```", 4..4),
        BlockTemplate::Table => (
            "| Column 1 | Column 2 |\n| -------- | -------- |\n|          |          |",
            2..10,
        ),
        BlockTemplate::Divider => ("---", 3..3),
        // The cursor at the end of the diagram, ready for its next line.
        BlockTemplate::Mermaid => ("```mermaid\ngraph TD\n  A[Start] --> B[End]\n```", 41..41),
    };
    let (text, block_start) = set_off(text, offset, block);
    BlockInsertion {
        text,
        block: block_start..block_start + block.len(),
        selection,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn toggle_wrap(text: &str, selection: Range<usize>, marker: &'static str) -> FormatEdit {
        run(Command::Wrap(marker), text, selection)
    }

    fn toggle_link(text: &str, selection: Range<usize>) -> FormatEdit {
        run(Command::Link, text, selection)
    }

    fn set_line_prefix(text: &str, selection: Range<usize>, prefix: LinePrefix) -> FormatEdit {
        run(Command::Prefix(prefix), text, selection)
    }

    /// Applies the edit and marks the resulting selection with `«»`.
    fn applied(text: &str, format: FormatEdit) -> String {
        let mut result = text.to_string();
        for (range, replacement) in format.edits.iter().rev() {
            result.replace_range(range.clone(), replacement);
        }
        result.insert_str(format.selection.end, "»");
        result.insert_str(format.selection.start, "«");
        result
    }

    /// Splits `a «b» c` into the text and the selected range.
    fn marked(text: &str) -> (String, Range<usize>) {
        let start = text.find('«').expect("a selection start");
        let end = text.find('»').expect("a selection end") - '«'.len_utf8();
        (text.replace(['«', '»'], ""), start..end)
    }

    #[track_caller]
    fn assert_wrap(input: &str, marker: &'static str, expected: &str) {
        let (text, selection) = marked(input);
        assert_eq!(
            applied(&text, toggle_wrap(&text, selection, marker)),
            expected
        );
    }

    #[track_caller]
    fn assert_link(input: &str, expected: &str) {
        let (text, selection) = marked(input);
        assert_eq!(applied(&text, toggle_link(&text, selection)), expected);
    }

    #[track_caller]
    fn assert_prefix(input: &str, prefix: LinePrefix, expected: &str) {
        let (text, selection) = marked(input);
        assert_eq!(
            applied(&text, set_line_prefix(&text, selection, prefix)),
            expected
        );
    }

    #[test]
    fn wraps_and_unwraps_a_selection() {
        for marker in ["**", "_", "~~", "`"] {
            let wrapped = format!("say {marker}«word»{marker} now");
            assert_wrap("say «word» now", marker, &wrapped);
            assert_wrap(&wrapped, marker, "say «word» now");
            // The markers selected along with the word are removed too.
            assert_wrap(
                &format!("say «{marker}word{marker}» now"),
                marker,
                "say «word» now",
            );
        }
    }

    #[test]
    fn leaves_the_spaces_around_a_selection_outside_the_markers() {
        assert_wrap("say« word »now", "**", "say **«word»** now");
    }

    #[test]
    fn an_empty_selection_gets_a_pair_and_loses_it_again() {
        for marker in ["**", "_", "~~", "`"] {
            let paired = format!("a {marker}«»{marker} b");
            assert_wrap("a «» b", marker, &paired);
            assert_wrap(&paired, marker, "a «» b");
        }
    }

    #[test]
    fn a_doubled_underscore_is_bold_and_not_italic() {
        assert_wrap("__«word»__", "_", "___«word»___");
        assert_wrap("___«word»___", "_", "__«word»__");
    }

    #[test]
    fn italic_inside_bold_keeps_the_bold() {
        assert_wrap("***«word»***", "**", "*«word»*");
        assert_wrap("*«word»*", "**", "***«word»***");
    }

    #[test]
    fn wraps_multi_byte_text() {
        assert_wrap("một «đoạn văn» ngắn 🎉", "**", "một **«đoạn văn»** ngắn 🎉");
        assert_wrap("一 «二» 三", "_", "一 _«二»_ 三");
        assert_wrap("🎉«»", "`", "🎉`«»`");
    }

    #[test]
    fn a_selection_that_splits_a_character_changes_nothing() {
        assert_eq!(toggle_wrap("đ", 1..1, "**"), FormatEdit::unchanged(1..1));
        assert_eq!(toggle_link("đ", 0..9), FormatEdit::unchanged(0..9));
        assert_eq!(
            set_line_prefix("đ", 1..1, LinePrefix::Bullet),
            FormatEdit::unchanged(1..1)
        );
    }

    #[test]
    fn makes_a_link_with_the_url_selected() {
        assert_link("see «the docs» now", "see [the docs](«url») now");
        assert_link("see «» now", "see [text](«url») now");
    }

    #[test]
    fn removes_a_link_from_wherever_the_cursor_is_in_it() {
        assert_link(
            "see [the «docs»](https://a.b/c_(d)) now",
            "see «the docs» now",
        );
        assert_link("see «[docs](url)» now", "see «docs» now");
        assert_link("see [docs](«url») now", "see «docs» now");
        assert_link("see [do«»cs](url) now", "see «docs» now");
    }

    #[test]
    fn an_image_or_a_neighbouring_link_is_not_removed() {
        assert_link("![«alt»](a.png)", "![[alt](«url»)](a.png)");
        assert_link("[a](b)«» c", "[a](b)[text](«url») c");
    }

    #[test]
    fn adds_replaces_and_removes_a_line_prefix() {
        assert_prefix("ti«»tle", LinePrefix::Heading(2), "## ti«»tle");
        assert_prefix("## ti«»tle", LinePrefix::Heading(3), "### ti«»tle");
        assert_prefix("## ti«»tle", LinePrefix::Heading(2), "ti«»tle");
        assert_prefix("- it«»em", LinePrefix::Task, "- [ ] it«»em");
        assert_prefix("- [x] it«»em", LinePrefix::Bullet, "- it«»em");
        assert_prefix("12. it«»em", LinePrefix::Quote, "> it«»em");
        assert_prefix("> it«»em", LinePrefix::Body, "it«»em");
        assert_prefix("  * it«»em", LinePrefix::Numbered, "  1. it«»em");
        assert_prefix("#hashtag«»", LinePrefix::Body, "#hashtag«»");
    }

    #[test]
    fn starts_a_list_on_an_empty_line_with_the_cursor_after_it() {
        assert_prefix("«»", LinePrefix::Bullet, "- «»");
        assert_prefix("a\n«»\nb", LinePrefix::Task, "a\n- [ ] «»\nb");
    }

    #[test]
    fn prefixes_every_selected_line_and_numbers_them() {
        assert_prefix(
            "«one\n\n- two\nthree»\nfour",
            LinePrefix::Numbered,
            "1. «one\n\n2. two\n3. three»\nfour",
        );
        assert_prefix("«1. one\n2. two»", LinePrefix::Numbered, "«one\ntwo»");
        assert_prefix(
            "«a\n  b\n  c\nd»",
            LinePrefix::Numbered,
            "1. «a\n   1. b\n   2. c\n2. d»",
        );
    }

    #[test]
    fn a_selection_ending_at_the_start_of_a_line_leaves_that_line() {
        assert_prefix("«one\n»two", LinePrefix::Bullet, "- «one\n»two");
    }

    #[test]
    fn a_quote_covers_the_blank_lines_inside_it() {
        assert_prefix("«a\n\nb»", LinePrefix::Quote, "> «a\n> \n> b»");
        assert_prefix("«> a\n> \n> b»", LinePrefix::Quote, "«a\n\nb»");
    }

    #[test]
    fn a_selection_of_several_spans_is_never_broken() {
        assert_wrap("«**a** **b**»", "**", "«a b»");
        assert_wrap("«~~a~~ ~~b~~»", "~~", "«a b»");
        assert_wrap("«`a` and `b`»", "`", "`«a and b»`");
        assert_wrap("«_a_ and _b_»", "_", "_«a and b»_");
        assert_wrap("«**a** and b»", "**", "**«a and b»**");
    }

    #[test]
    fn underscores_inside_a_word_are_not_markers() {
        assert_wrap("snake_«case»_name", "_", "snake_*«case»*_name");
    }

    #[test]
    fn a_selection_inside_or_across_a_span_unwraps_the_span() {
        assert_wrap("«**wor»d**", "**", "«wor»d");
        assert_wrap("~~hello «world»~~", "~~", "hello «world»");
        assert_wrap("`hello «world»`", "`", "hello «world»");
        assert_wrap("**wo«»rd**", "**", "wo«»rd");
    }

    #[test]
    fn wraps_each_line_after_its_prefix() {
        assert_wrap("«- item»", "**", "- **«item»**");
        assert_wrap("«# Title»", "**", "# **«Title»**");
        assert_wrap("«- a\n- b»", "**", "- **«a**\n- **b»**");
        assert_wrap("> - [ ] «task»", "**", "> - [ ] **«task»**");
        assert_wrap("«one\ntwo»", "**", "**«one\ntwo»**");
        assert_wrap("«- **a**\n- b»", "**", "- **«a**\n- **b»**");
        assert_wrap("«- **a**\n- **b**»", "**", "«- a\n- b»");
        assert_link("«- item»", "- [item](«url»)");
        assert_link("«- a\n- b»", "- [a](«url»)\n- [b](url)");
    }

    #[test]
    fn italic_inside_a_word_uses_asterisks() {
        assert_wrap("これは«重要»です", "_", "これは*«重要»*です");
        assert_wrap("«test»s", "_", "*«test»*s");
        assert_wrap("これは*«重要»*です", "_", "これは«重要»です");
        assert_wrap("*«word»*", "_", "«word»");
        assert_wrap("ab«»cd", "_", "ab*«»*cd");
        assert_wrap("ab*«»*cd", "_", "ab«»cd");
    }

    #[test]
    fn a_link_label_over_two_lines_is_still_one_link() {
        assert_link("[the long\n«»docs](u)", "«the long\ndocs»");
    }

    #[test]
    fn reference_links_and_autolinks_are_left_alone() {
        for input in [
            // The definition of a reference is usually in another block.
            "«[a][r]»",
            "[«a»][r]",
            "[a«»][r]",
            "[a][«r»]",
            "đọc [«tài liệu 🎉»][r] nhé",
            "[«a»][]",
            "[«a»][r]\n\n[r]: u",
            "<https://«a.b»>",
            "🎉<https://a«».b>",
            "<«name»@example.com>",
            "«see [a][r] and [b](u)»",
        ] {
            assert_link(input, input);
        }
        // A cursor beside one is not on it, and bare brackets are only text.
        assert_link("[a][r]«» b", "[a][r][text](«url») b");
        assert_link("see «[1]» now", "see [[1]](«url») now");
        assert_link("«đ» [a][r]", "[đ](«url») [a][r]");
    }

    #[test]
    fn brackets_that_would_end_a_link_early_are_escaped() {
        assert_link("«a]b»", "[a\\]b](«url»)");
        assert_link("«a[b»", "[a\\[b](«url»)");
        assert_link("«[a] `]`»", "[[a] `]`](«url»)");
    }

    #[test]
    fn a_command_reads_the_block_once_however_many_lines_it_has() {
        let text = "- mục 🎉 `[` ] and `đ`\n".repeat(40);
        let selection = 0..text.len() - 1;
        let reads = |command: &dyn Fn() -> FormatEdit| {
            let before = PARSES.get();
            let edit = command();
            (PARSES.get() - before, edit)
        };
        let (parses, link) = reads(&|| toggle_link(&text, selection.clone()));
        assert_eq!(parses, 1, "a link");
        // Only the bracket outside the code of each line is escaped.
        let escapes = link.edits.iter().filter(|(_, added)| added == "\\").count();
        assert_eq!(escapes, 40);
        let (parses, _) = reads(&|| toggle_wrap(&text, selection.clone(), "**"));
        assert_eq!(parses, 1, "a wrap");
        for prefix in PREFIXES {
            let (parses, _) = reads(&|| set_line_prefix(&text, selection.clone(), prefix));
            assert_eq!(parses, 1, "{prefix:?}");
        }
        // A cursor is looked at more closely, from the same reading.
        let (parses, _) = reads(&|| toggle_wrap(&text, 2..2, "_"));
        assert_eq!(parses, 1, "a cursor");
    }

    #[test]
    fn a_selection_of_only_spaces_becomes_a_cursor() {
        assert_wrap("a«   »b", "**", "a**«»**   b");
    }

    #[test]
    fn a_task_that_is_done_stays_done() {
        assert_prefix(
            "«- [x] done\n- todo»",
            LinePrefix::Task,
            "«- [x] done\n- [ ] todo»",
        );
    }

    #[test]
    fn nested_items_are_indented_past_their_parents_marker() {
        assert_prefix("«- a\n  - b»", LinePrefix::Numbered, "1. «a\n   1. b»");
        assert_prefix("«1. a\n   1. b»", LinePrefix::Bullet, "- «a\n  - b»");
    }

    #[test]
    fn a_list_inside_a_quote_stays_inside_it() {
        assert_prefix("> - it«»em", LinePrefix::Bullet, "> it«»em");
        assert_prefix("> - it«»em", LinePrefix::Numbered, "> 1. it«»em");
    }

    #[test]
    fn inline_code_takes_more_backticks_than_the_text_holds() {
        for (plain, code) in [
            ("«a`b»", "``«a`b»``"),
            ("«a``b»", "```«a``b»```"),
            ("«a`b``c»", "```«a`b``c»```"),
            ("«đ`ệ🎉»", "``«đ`ệ🎉»``"),
            ("«`a»", "`` «`a» ``"),
            ("«🎉`»", "`` «🎉`» ``"),
            ("«`»", "`` «`» ``"),
        ] {
            assert_wrap(&format!("say {plain} now"), "`", &format!("say {code} now"));
            assert_wrap(&format!("say {code} now"), "`", &format!("say {plain} now"));
        }
        // The backticks of a span that is taken into the new one do not count.
        assert_wrap("«`` `x `` and y»", "`", "`` «`x and y» ``");
    }

    #[test]
    fn inline_code_loses_one_space_from_each_side_only() {
        assert_wrap("a «`  b  `» c", "`", "a « b » c");
        assert_wrap("«` đ`»", "`", "« đ»");
        assert_wrap("«`🎉 `»", "`", "«🎉 »");
        // All spaces: none of them is padding.
        assert_wrap("a «`  `» b", "`", "a «  » b");
        assert_wrap("a ` đ«»🎉 ` b", "`", "a đ«»🎉 b");
    }

    const PREFIXES: [LinePrefix; 6] = [
        LinePrefix::Body,
        LinePrefix::Heading(2),
        LinePrefix::Bullet,
        LinePrefix::Numbered,
        LinePrefix::Task,
        LinePrefix::Quote,
    ];

    /// No formatting command changes the text or the selection of `input`.
    #[track_caller]
    fn assert_untouched(input: &str) {
        for marker in ["**", "_", "~~", "`"] {
            assert_wrap(input, marker, input);
        }
        assert_link(input, input);
        for prefix in PREFIXES {
            assert_prefix(input, prefix, input);
        }
    }

    #[test]
    fn code_blocks_take_no_formatting() {
        for input in [
            "«```\na\n```»",
            "```\n«a»\n```",
            "```\nđ🎉«»\n```",
            "```\na\n```«»",
            "```\n«»\n```",
            "```\nunclosed\n«»",
            "«    a»",
            "«»    a",
            "> ```\n> «a»\n> ```",
            "- b\n\n  ```\n  «x»\n  ```",
            "- «b\n\n  ```\n  x»\n  ```",
        ] {
            assert_untouched(input);
        }
        // The rest of a list that holds code is formatted as usual.
        assert_wrap(
            "- «b»\n\n  ```\n  x\n  ```",
            "**",
            "- **«b»**\n\n  ```\n  x\n  ```",
        );
        // Nor does a code block reach into the line after it.
        for before in [
            "- a\n\n      code\n\n  ",
            "> ```\n> x\n> ```\n> ",
            ">     code\n>\n> ",
        ] {
            assert_wrap(&format!("{before}«b»"), "**", &format!("{before}**«b»**"));
        }
    }

    #[test]
    fn a_table_is_only_formatted_inside_one_cell() {
        for input in [
            "«| a | b |\n|---|---|\n| 1 | 2 |»",
            "| «a | b» |\n|---|---|",
            "| a |\n|---|\n| «1 |\n| 2» |",
            "«> | đ |\n> |---|»",
        ] {
            assert_untouched(input);
        }
        // A line prefix goes in front of the row's first pipe, wherever the cursor is.
        for prefix in PREFIXES {
            let row = "| đ«» | 🎉 |\n|---|---|";
            assert_prefix(row, prefix, row);
        }
        assert_wrap(
            "| «đ» | 🎉 |\n|---|---|",
            "**",
            "| **«đ»** | 🎉 |\n|---|---|",
        );
        assert_wrap("| a«» |\n|---|", "**", "| a**«»** |\n|---|");
        assert_link("| «a» |\n|---|", "| [a](«url») |\n|---|");
        // A line typed below a table, past its line break, is not the table.
        assert_prefix("| a |\n|---|\n«»", LinePrefix::Bullet, "| a |\n|---|\n- «»");
    }

    #[test]
    fn a_wrap_in_a_table_stays_inside_the_content_of_one_cell() {
        for input in [
            // Before the first pipe of a row and after its last one.
            "«»| đ | b |\n|---|---|\n| 🎉 | 2 |",
            "| đ | b |«»\n|---|---|\n| 🎉 | 2 |",
            "| đ | b |\n|---|---|\n«»| 🎉 | 2 |",
            "| đ | b |\n|---|---|\n| 🎉 | 2 |«»",
            "> | đ |\n> |---|\n«»> | 🎉 |",
            "| đ | b |\n|---|---|\n| 🎉 |\n«»| 2 | 3 |",
            "| đ | b |\n|---|---|\n| 🎉 |«»",
            // Anywhere in the delimiter row.
            "| đ | b |\n|-«--»|---|\n| 🎉 | 2 |",
            "| đ | b |\n|---|«»---|\n| 🎉 | 2 |",
            "| đ | b |\n|---|---|«»\n| 🎉 | 2 |",
            // Across cells, and past the last one.
            "| «đ | b» |\n|---|---|",
            "| đ | «b |» \n|---|---|",
        ] {
            for marker in ["**", "_", "~~", "`"] {
                assert_wrap(input, marker, input);
            }
            assert_link(input, input);
        }
        // Empty cells, a pipe that is escaped, and rows written without the outer pipes.
        assert_wrap("|«»| 🎉 |\n|---|---|", "**", "|**«»**| 🎉 |\n|---|---|");
        assert_wrap(
            "| đ |    «»    |\n|---|---|",
            "**",
            "| đ |    **«»**    |\n|---|---|",
        );
        assert_wrap("| «đ \\| 🎉» |\n|---|", "**", "| **«đ \\| 🎉»** |\n|---|");
        assert_wrap("«đ» | b\n--|--", "**", "**«đ»** | b\n--|--");
        assert_wrap(
            "a | b\n--|--\n 🎉 | «đ»",
            "**",
            "a | b\n--|--\n 🎉 | **«đ»**",
        );
        assert_link("a | «đ 🎉»\n--|--", "a | [đ 🎉](«url»)\n--|--");
    }

    #[test]
    fn the_underline_of_a_heading_is_not_formatted() {
        assert_wrap("«Title\n===»", "**", "**«Title»**\n===");
        assert_wrap("«Tiêu đề 🎉\n---»", "_", "_«Tiêu đề 🎉»_\n---");
        assert_wrap("«một\nhai\n===»", "~~", "~~«một\nhai»~~\n===");
        assert_wrap("> «Title\n> ===»", "**", "> **«Title»**\n> ===");
        assert_wrap("- «Title\n  ---»", "`", "- `«Title»`\n  ---");
        assert_link("«Title\n===»", "[Title](«url»)\n===");
        // There is nothing to format on the underline itself.
        assert_untouched("Title\n=«»==");
        assert_untouched("Title\n«---»");
    }

    #[test]
    fn a_hash_heading_takes_the_place_of_an_underline() {
        assert_prefix("Ti«»tle\n---", LinePrefix::Heading(2), "## Ti«»tle");
        assert_prefix("«Title\n---»", LinePrefix::Heading(2), "## «Title»");
        assert_prefix(
            "Tiêu đề 🎉«»\n===",
            LinePrefix::Heading(1),
            "# Tiêu đề 🎉«»",
        );
        assert_prefix(
            "«- Một\n  ===\n- Hai 🎉\n  ---»",
            LinePrefix::Heading(2),
            "## «Một\n## Hai 🎉»",
        );
        // What follows the underline in the same block is left as it was.
        assert_prefix(
            "> Ti«»tle\n> ===\n>\n> more",
            LinePrefix::Heading(2),
            "## Ti«»tle\n>\n> more",
        );
        assert_wrap(
            "- Title\n  ---\n\n  «more»",
            "**",
            "- Title\n  ---\n\n  **«more»**",
        );
    }

    #[test]
    fn a_link_definition_is_never_wrapped() {
        for marker in ["**", "_", "~~", "`"] {
            assert_wrap(
                "«Xem [tài liệu 🎉][d].\n\n[d]: https://x.y»",
                marker,
                &format!("{marker}«Xem [tài liệu 🎉][d].»{marker}\n\n[d]: https://x.y"),
            );
        }
        assert_link(
            "«Đọc đi 🎉.\n\n[d]: https://x.y»",
            "[Đọc đi 🎉.](«url»)\n\n[d]: https://x.y",
        );
        // A second definition of a label and a title on a line of its own are definitions too.
        assert_wrap(
            "«đ\n\n[d]: u\n[d]: v\n  \"t 🎉\"\n[e]:\n  w»",
            "**",
            "**«đ»**\n\n[d]: u\n[d]: v\n  \"t 🎉\"\n[e]:\n  w",
        );
        assert_wrap("> «a\n>\n> [d]: u»", "**", "> **«a»**\n>\n> [d]: u");
        // What only looks like a definition is the text of a paragraph.
        assert_wrap("«đ\n[d]: u»", "**", "**«đ\n[d]: u»**");
        for input in [
            "a\n\n[d]: https://x.y«»",
            "a\n\n«»[d]: https://x.y",
            "a\n\n«[d]: https://x.y»",
            "> [!NOTE]«»\n> đ",
        ] {
            for marker in ["**", "_", "~~", "`"] {
                assert_wrap(input, marker, input);
            }
            assert_link(input, input);
        }
    }

    #[test]
    fn a_link_definition_takes_no_line_prefix() {
        assert_prefix(
            "«Xem [tài liệu 🎉][d].\n\n[d]: https://x.y»",
            LinePrefix::Heading(2),
            "## «Xem [tài liệu 🎉][d].\n\n[d]: https://x.y»",
        );
        for (prefix, marker) in [
            (LinePrefix::Bullet, "- "),
            (LinePrefix::Numbered, "1. "),
            (LinePrefix::Task, "- [ ] "),
        ] {
            assert_prefix(
                "«đ 🎉\n\n[d]: u»",
                prefix,
                &format!("{marker}«đ 🎉\n\n[d]: u»"),
            );
        }
        assert_prefix("«đ\n\n[d]: u»", LinePrefix::Quote, "> «đ\n> \n[d]: u»");
        for prefix in PREFIXES {
            let cursor = "a\n\n[d]: https://x.y«»";
            assert_prefix(cursor, prefix, cursor);
        }
        // A list command does not take the quote off a definition that has nothing with it.
        for prefix in [LinePrefix::Bullet, LinePrefix::Heading(1)] {
            assert_prefix("> [d]: đ«»", prefix, "> [d]: đ«»");
        }
        // Taking a quote off takes it off the definitions inside as well.
        assert_prefix("«> a\n> \n> [d]: u»", LinePrefix::Quote, "«a\n\n[d]: u»");
    }

    #[test]
    fn a_new_marker_takes_the_place_of_an_underline() {
        for (prefix, marker) in [
            (LinePrefix::Bullet, "- "),
            (LinePrefix::Numbered, "1. "),
            (LinePrefix::Task, "- [ ] "),
            (LinePrefix::Quote, "> "),
            (LinePrefix::Body, ""),
        ] {
            assert_prefix(
                "«Tiêu đề 🎉\n===»",
                prefix,
                &format!("{marker}«Tiêu đề 🎉»"),
            );
            assert_prefix("Ti«»tle\n---", prefix, &format!("{marker}Ti«»tle"));
        }
        assert_prefix(
            "«A 🎉\n===\n\nđ\n---»",
            LinePrefix::Bullet,
            "- «A 🎉\n\n- đ»",
        );
        assert_prefix("«- Tiêu đề\n  ===»", LinePrefix::Numbered, "1. «Tiêu đề»");
        // Taking a quote off leaves the heading, whether or not its underline is selected.
        assert_prefix(
            "«> Tiêu đề 🎉\n> ===»",
            LinePrefix::Quote,
            "«Tiêu đề 🎉\n===»",
        );
        assert_prefix(
            "> «Tiêu đề 🎉»\n> ===",
            LinePrefix::Quote,
            "«Tiêu đề 🎉»\n===",
        );
    }

    #[test]
    fn what_belongs_to_an_item_moves_with_its_marker() {
        // Nested lists, a second paragraph and a code block, none of them selected.
        assert_prefix(
            "- «»a\n  - b 🎉\n  - c",
            LinePrefix::Numbered,
            "1. «»a\n   - b 🎉\n   - c",
        );
        assert_prefix(
            "- «»a\n\n  đoạn 🎉",
            LinePrefix::Numbered,
            "1. «»a\n\n   đoạn 🎉",
        );
        assert_prefix(
            "- «»a\n\n  ```\n  x 🎉\n    y\n  ```",
            LinePrefix::Numbered,
            "1. «»a\n\n   ```\n   x 🎉\n     y\n   ```",
        );
        // A marker that gets narrower, and one that goes.
        assert_prefix("10. «»a\n    - b 🎉", LinePrefix::Bullet, "- «»a\n  - b 🎉");
        assert_prefix(
            "- «»a\n  - b\n\n  đ 🎉",
            LinePrefix::Bullet,
            "«»a\n- b\n\nđ 🎉",
        );
        assert_prefix(
            "> - «»a\n>   - b 🎉",
            LinePrefix::Numbered,
            "> 1. «»a\n>    - b 🎉",
        );
        // Taking the marker off a heading keeps its underline.
        assert_prefix("- Đầu «»đề\n  ===", LinePrefix::Bullet, "Đầu «»đề\n===");
        // Lines that are only on the item's paragraph by lazy continuation stay where they are.
        assert_prefix("- «»a\nđ\n- c", LinePrefix::Numbered, "1. «»a\nđ\n- c");
    }

    #[test]
    fn a_continuation_line_is_not_made_an_item_of_its_own() {
        let list = "«- một\n  thêm 🎉\n- hai»";
        assert_prefix(list, LinePrefix::Numbered, "1. «một\n   thêm 🎉\n2. hai»");
        assert_prefix(list, LinePrefix::Task, "- [ ] «một\n  thêm 🎉\n- [ ] hai»");
        // They do not count against the list being bulleted already.
        assert_prefix(list, LinePrefix::Bullet, "«một\nthêm 🎉\nhai»");
        assert_prefix(
            "«- a\n\n  đoạn 🎉\n- b»",
            LinePrefix::Numbered,
            "1. «a\n\n   đoạn 🎉\n2. b»",
        );
        assert_prefix(
            "«- a\n  - b\n    thêm 🎉»",
            LinePrefix::Numbered,
            "1. «a\n   1. b\n      thêm 🎉»",
        );
        assert_prefix(
            "> «- a\n>   đ\n> - b»",
            LinePrefix::Numbered,
            "> 1. «a\n>    đ\n> 2. b»",
        );
        // One that only runs on, not indented, is still numbered.
        assert_prefix("«- a\nđ»", LinePrefix::Numbered, "1. «a\n2. đ»");
        // On its own, a continuation line has no marker to change.
        for prefix in [LinePrefix::Bullet, LinePrefix::Numbered, LinePrefix::Task] {
            assert_prefix("- a\n  thêm 🎉«»", prefix, "- a\n  thêm 🎉«»");
        }
    }

    #[test]
    fn a_tab_after_a_marker_is_a_marker() {
        assert_wrap("«-\ta 🎉\n-\tđ»", "**", "-\t**«a 🎉**\n-\t**đ»**");
        assert_wrap("«#\tTiêu đề»", "**", "#\t**«Tiêu đề»**");
        assert_wrap("«>\tđ 🎉»", "**", ">\t**«đ 🎉»**");
        assert_link("«1.\tđ»", "1.\t[đ](«url»)");
        assert_prefix("-\t«»a 🎉", LinePrefix::Bullet, "«»a 🎉");
        assert_prefix("-\t«»a 🎉", LinePrefix::Body, "«»a 🎉");
        assert_prefix("-\t[x]\t«»đ", LinePrefix::Task, "«»đ");
        assert_prefix("#\t«»đ", LinePrefix::Heading(1), "«»đ");
        // What belongs to the item is measured in columns, a tab reaching the next fourth one.
        assert_prefix(
            "-\t«»a\n\n\tđ 🎉",
            LinePrefix::Numbered,
            "1. «»a\n\n   đ 🎉",
        );
        assert_prefix(
            "- «»a\n\n\tđ 🎉",
            LinePrefix::Numbered,
            "1. «»a\n\n     đ 🎉",
        );
    }

    #[test]
    fn a_wrap_leaves_what_shows_it_as_written_alone() {
        // A link's destination, a link cut in two, an HTML block and a divider.
        for input in [
            "xem [đ 🎉](«u»)",
            "xem [đ 🎉](u«»v)",
            "![ảnh 🎉](«a.png»)",
            "!«»[ảnh](a.png)",
            "[đ][«r 🎉»]",
            "<https://«a.b»/🎉>",
            "«[đ 🎉](u»)",
            "«xem [đ» 🎉](u)",
            "«<div>\nđ 🎉\n</div>»",
            "<div>«»\n</div>",
            "đ 🎉\n\n«---»",
            "đ 🎉\n\n---«»",
            "đ 🎉\n\n«»---",
            "> «đ\n>\n> ---»",
        ] {
            for marker in ["**", "_", "~~", "`"] {
                assert_wrap(input, marker, input);
            }
        }
        // Inline code shows markers as written. Code itself toggles it off.
        for input in ["`«đ» 🎉`", "`đ «»🎉`", "«`đ» 🎉`", "`đ «🎉` x»"] {
            for marker in ["**", "_", "~~"] {
                assert_wrap(input, marker, input);
            }
            assert_link(input, input);
        }
        for input in [
            "![ảnh 🎉](«a.png»)",
            "«<div>\nđ\n</div>»",
            "<div>đ«»</div>",
            "đ\n\n---«»",
        ] {
            assert_link(input, input);
        }
        // Around the whole of a link or of code, and inside a link's label, a wrap is as usual.
        assert_wrap("«[đ](u) 🎉»", "**", "**«[đ](u) 🎉»**");
        assert_wrap("«`đ` 🎉»", "**", "**«`đ` 🎉»**");
        assert_wrap("[«đ 🎉»](u)", "**", "[**«đ 🎉»**](u)");
        assert_wrap("[![«đ»](a.png)](u)", "_", "[![_«đ»_](a.png)](u)");
        assert_wrap("[«đ»](u)", "`", "[`«đ»`](u)");
    }

    #[test]
    fn a_link_stays_whole_when_bold_follows() {
        let (text, selection) = marked("xem «tài liệu 🎉» nhé");
        let link = toggle_link(&text, selection);
        let linked = applied(&text, link);
        assert_eq!(linked, "xem [tài liệu 🎉](«url») nhé");
        assert_wrap(&linked, "**", &linked);
    }

    #[test]
    fn no_marker_is_written_where_a_backslash_would_escape_it() {
        for input in [
            "«đ 🎉\\»",
            "«đ\\» 🎉",
            "đ\\«»",
            "«a\\\\\\»",
            "«- đ 🎉\\\n- b»",
        ] {
            for marker in ["**", "_", "~~"] {
                assert_wrap(input, marker, input);
            }
            assert_link(input, input);
        }
        assert_wrap("đ\\«»", "`", "đ\\«»");
        // A backslash that is itself escaped is only a backslash, and none escapes inside code.
        assert_wrap("«đ\\\\»", "**", "**«đ\\\\»**");
        assert_wrap("«đ 🎉\\»", "`", "`«đ 🎉\\»`");
    }

    #[test]
    fn no_wrap_starts_right_after_a_backslash_that_would_escape_it() {
        for input in ["\\«đ 🎉»", "🎉 \\«đ» một", "\\\\\\«đ»", "- đ \\«🎉»"] {
            // Outside code a backslash escapes the backtick that opens it too.
            for marker in ["**", "_", "~~", "`"] {
                assert_wrap(input, marker, input);
            }
            assert_link(input, input);
        }
        // A backslash that is itself escaped is only a backslash.
        assert_wrap("\\\\«đ»", "**", "\\\\**«đ»**");
        assert_link("\\\\«đ»", "\\\\[đ](«url»)");
        // A space between them keeps the marker clear of it.
        assert_wrap("\\« đ»", "**", "\\ **«đ»**");
    }

    fn run(command: Command, text: &str, selection: Range<usize>) -> FormatEdit {
        format(command, text, selection, Surroundings::default())
    }

    use LinePrefix::{Body, Bullet, Heading, Numbered, Quote, Task};

    const BOLD: Command = Command::Wrap("**");
    const ITALIC: Command = Command::Wrap("_");
    const STRIKE: Command = Command::Wrap("~~");
    const CODE: Command = Command::Wrap("`");
    const STYLES: [Command; 5] = [BOLD, ITALIC, STRIKE, CODE, Command::Link];

    /// Runs every row, so that one that fails does not hide the others.
    #[track_caller]
    fn assert_rows<S: AsRef<str>>(rows: impl IntoIterator<Item = (S, Command, S)>) {
        let failures = rows
            .into_iter()
            .filter_map(|(input, command, expected)| {
                let (input, expected) = (input.as_ref(), expected.as_ref());
                let (text, selection) = marked(input);
                let result = applied(&text, run(command, &text, selection));
                (result != expected).then(|| {
                    format!("{input:?} + {command:?}\n  left: {result:?}\n right: {expected:?}")
                })
            })
            .collect::<Vec<_>>();
        assert!(failures.is_empty(), "\n{}", failures.join("\n"));
    }

    fn row(input: &str, command: Command, expected: &str) -> (String, Command, String) {
        (input.to_string(), command, expected.to_string())
    }

    #[test]
    fn a_sublist_indented_with_a_tab_is_a_sublist() {
        assert_rows([
            (
                "«- a\n\t- b\n\t- c»",
                Command::Prefix(Numbered),
                "1. «a\n   1. b\n   2. c»",
            ),
            (
                "«- a\n\t- b\n\t\t- c»",
                Command::Prefix(Numbered),
                "1. «a\n   1. b\n      1. c»",
            ),
            ("«* a\n\t* b\n\t* c»", Command::Prefix(Bullet), "«a\nb\nc»"),
            (
                "«- [ ] a\n\t- [ ] b\n\t- [x] c»",
                Command::Prefix(Task),
                "«a\nb\nc»",
            ),
        ]);
    }

    #[test]
    fn a_line_that_stops_being_a_heading_or_an_item_is_kept_apart_from_the_next() {
        let mut rows = vec![
            row(
                "## T«»\n[d]: u",
                Command::Prefix(Heading(2)),
                "T«»\n\n[d]: u",
            ),
            row("> - a«»\n> ---", Command::Prefix(Bullet), "> a«»\n>\n> ---"),
            row("«# A\n# B»", Command::Prefix(Body), "«A\n\nB»"),
            // The line above takes it in just as well.
            row("- a\n- b«»", Command::Prefix(Bullet), "- a\n\nb«»"),
        ];
        for (prefix, marker) in [
            (Body, ""),
            (Bullet, "- "),
            (Numbered, "1. "),
            (Task, "- [ ] "),
            (Quote, "> "),
        ] {
            for heading in ["## T«»", "T«»\n===", "T«»\n---"] {
                for below in ["[d]: u", "text 🎉"] {
                    rows.push((
                        format!("{heading}\n{below}"),
                        Command::Prefix(prefix),
                        format!("{marker}T«»\n\n{below}"),
                    ));
                }
            }
        }
        assert_rows(rows);
    }

    #[test]
    fn a_line_that_leaves_a_quote_is_kept_apart_from_the_text_around_it() {
        for prefix in [Body, Quote] {
            assert_rows([
                ("đ\n> a«»", Command::Prefix(prefix), "đ\n\na«»"),
                ("> a«»\n---", Command::Prefix(prefix), "a«»\n\n---"),
            ]);
        }
    }

    #[test]
    fn a_block_is_kept_apart_from_what_is_around_it() {
        for (before, input, after, command, expected) in [
            ("", "# đ«»", "\ntext", Command::Prefix(Body), "đ«»\n"),
            ("text\n", "# đ«»", "", Command::Prefix(Body), "\nđ«»"),
            ("", "- đ«»", "\n---", Command::Prefix(Bullet), "đ«»\n"),
            (
                "",
                "# đ«»",
                "\n[d]: u",
                Command::Prefix(Heading(1)),
                "đ«»\n",
            ),
            ("", "# đ«»", "\n\ntext", Command::Prefix(Body), "đ«»"),
            // The offsets are those of the block, whatever is before it.
            ("một\n\n", "a «đ» b", "\n\nhai", BOLD, "a **«đ»** b"),
        ] {
            let (text, selection) = marked(input);
            let format = format(command, &text, selection, Surroundings { before, after });
            assert_eq!(
                applied(&text, format),
                expected,
                "{input:?} before {after:?}"
            );
        }
    }

    #[test]
    fn a_command_parses_its_text_and_its_result_once_each() {
        let text = "- một `k`\n- hai\n\n> # bốn\n\n****\n";
        let offsets = text.char_indices().map(|(at, _)| at);
        for offset in offsets.chain([text.len()]) {
            for command in PREFIXES.map(Command::Prefix).into_iter().chain(STYLES) {
                for selection in [offset..offset, 0..offset] {
                    let before = crate::formatting_guard::READS.get();
                    run(command, text, selection.clone());
                    let reads = crate::formatting_guard::READS.get() - before;
                    assert!(
                        reads <= 2,
                        "{command:?} at {selection:?} read {reads} times"
                    );
                }
            }
        }
    }

    #[test]
    fn text_that_only_looks_like_a_marker_is_left_alone() {
        assert_rows([
            (
                "«10. a\n    *\n    ---»",
                Command::Prefix(Body),
                "«10. a\n    *\n    ---»",
            ),
            ("a\n2. «»b", Command::Prefix(Body), "a\n2. «»b"),
        ]);
    }

    #[test]
    fn an_empty_item_is_not_started_right_below_a_paragraph() {
        // It would be the underline of a heading, or more of the text.
        assert_rows([
            ("đ\n«»", Command::Prefix(Bullet), "đ\n\n- «»"),
            ("> đ\n> «»", Command::Prefix(Numbered), "> đ\n>\n> 1. «»"),
            ("đ\n«»", Command::Prefix(Task), "đ\n- [ ] «»"),
            ("- đ\n«»", Command::Prefix(Bullet), "- đ\n- «»"),
        ]);
    }

    #[test]
    fn an_indented_blank_line_takes_a_marker_past_its_indentation() {
        assert_rows([
            (" «» ", Command::Prefix(Bullet), "  - «»"),
            (">«» ", Command::Prefix(Numbered), "> 1. «»"),
            ("«»  ", Command::Prefix(Quote), "  > «»"),
        ]);
    }

    #[test]
    fn a_blank_line_of_a_quote_is_blank_to_a_list() {
        assert_rows([
            (
                "«> - a\n>\n> - b»",
                Command::Prefix(Bullet),
                "«> a\n>\n> b»",
            ),
            (
                "«> - a\n>\n> - b»",
                Command::Prefix(Numbered),
                "«> 1. a\n>\n> 2. b»",
            ),
            (
                "«> - a\n>\n> - b»",
                Command::Prefix(Task),
                "«> - [ ] a\n>\n> - [ ] b»",
            ),
            (
                "«> - a\n>\n>   para\n> - b»",
                Command::Prefix(Numbered),
                "«> 1. a\n>\n>    para\n> 2. b»",
            ),
        ]);
    }

    #[test]
    fn what_is_nested_goes_where_its_parent_went() {
        let mut rows = vec![
            row(
                "«1. a\n\n   1. b\n\n      1. c»",
                Command::Prefix(Numbered),
                "«a\n\nb\n\nc»",
            ),
            row("10. a«»\n\n    b", Command::Prefix(Body), "a«»\n\nb"),
            row(
                "10. a«»\n\n    b",
                Command::Prefix(Heading(2)),
                "## a«»\n\nb",
            ),
            row("10. a«»\n\n    b", Command::Prefix(Quote), "> a«»\n\nb"),
        ];
        for prefix in [Bullet, Body] {
            rows.push(row(
                "«- a\n\n  - b\n\n    - c»",
                Command::Prefix(prefix),
                "«a\n\nb\n\nc»",
            ));
            rows.push(row(
                "«- a\n  - b\n    - c\n\n      d»",
                Command::Prefix(prefix),
                "«a\nb\nc\n\nd»",
            ));
        }
        assert_rows(rows);
    }

    #[test]
    fn a_cursor_in_a_prefix_writes_after_it() {
        assert_rows([
            ("«»- a", BOLD, "- **«»**a"),
            ("«»- a", CODE, "- `«»`a"),
            ("«»- a", Command::Link, "- [text](«url»)a"),
            ("«»## a", BOLD, "## **«»**a"),
            ("-«» a", BOLD, "- **«»**a"),
            (">«» - đ", BOLD, "> - **«»**đ"),
            ("#«» ", CODE, "# `«»`"),
            ("«# đ»", CODE, "# `«đ»`"),
            // Text right above a definition would take it in.
            ("a\n\n«»\n[d]: u", ITALIC, "a\n\n«»\n[d]: u"),
            ("a\n\n«»\n[d]: u", Command::Link, "a\n\n«»\n[d]: u"),
        ]);
    }

    #[test]
    fn a_footnote_definition_keeps_its_label() {
        let mut rows = vec![
            ("«[^1]: note»", BOLD, "[^1]: **«note»**"),
            ("«[^1]: note»", CODE, "[^1]: `«note»`"),
            ("«[^1]: note»", Command::Link, "[^1]: [note](«url»)"),
            ("«»[^1]: note", BOLD, "[^1]: **«»**note"),
        ];
        for prefix in [Heading(2), Bullet, Numbered, Task, Quote] {
            for input in ["«[^1]: note»", "[^1]: no«»te"] {
                rows.push((input, Command::Prefix(prefix), input));
            }
        }
        assert_rows(rows);
    }

    #[test]
    fn an_empty_pair_comes_off_wherever_it_was_put() {
        let mut rows = vec![
            row("> «»\n> b", STRIKE, "> «»\n> b"),
            row("«»b\n\nc", STRIKE, "«»b\n\nc"),
            row("> ~~«»~~\n> b", STRIKE, "> «»\n> b"),
        ];
        for before in ["- ", "", "a\n\n", "> "] {
            let plain = format!("{before}«»");
            for (command, marker) in [(BOLD, "**"), (ITALIC, "_"), (CODE, "`")] {
                let paired = format!("{before}{marker}«»{marker}");
                rows.push(row(&plain, command, &paired));
                rows.push(row(&paired, command, &plain));
            }
            // Four tildes would open a code block.
            rows.push(row(&plain, STRIKE, &plain));
        }
        assert_rows(rows);
    }

    #[test]
    fn a_style_comes_off_from_inside_code_or_an_address() {
        assert_rows([
            ("**see `co«»de` now**", BOLD, "see `co«»de` now"),
            ("_[a](«u»)_", ITALIC, "[a](«u»)"),
        ]);
    }

    #[test]
    fn nothing_is_written_inside_html_a_footnote_reference_or_an_entity() {
        let inputs = [
            "a <b cl«as»s=\"x\">t</b>",
            "a <br«»> b",
            "a[^1«»] b",
            "a &a«m»p; b",
        ];
        assert_rows(
            inputs
                .into_iter()
                .flat_map(|input| STYLES.map(|command| (input, command, input))),
        );
    }

    #[test]
    fn a_line_that_only_runs_on_does_not_keep_a_list_from_coming_off() {
        assert_rows([
            ("«- a\nlazy\n- b»", Command::Prefix(Bullet), "«a\nlazy\nb»"),
            (
                "«- a\nlazy\n- b»",
                Command::Prefix(Numbered),
                "1. «a\n2. lazy\n3. b»",
            ),
            ("> «- a\nlazy»", Command::Prefix(Bullet), "> «a\nlazy»"),
        ]);
    }

    #[track_caller]
    fn assert_insertion(text: &str, offset: usize, template: BlockTemplate, expected: &str) {
        let insertion = insert_block(text, offset, template);
        let mut result = text.to_string();
        result.insert_str(offset, &insertion.text);
        result.insert_str(insertion.block.end, "»");
        result.insert_str(insertion.block.start, "«");
        assert_eq!(result, expected);
    }

    #[test]
    fn inserts_a_block_with_blank_lines_around_it() {
        let divider = BlockTemplate::Divider;
        assert_insertion("", 0, divider, "«---»\n");
        // Without the blank line `---` would turn the paragraph into a heading.
        assert_insertion("text", 4, divider, "text\n\n«---»\n");
        assert_insertion("text\n", 5, divider, "text\n\n«---»\n");
        assert_insertion("text\n\n", 6, divider, "text\n\n«---»\n");
        assert_insertion("a\n\nb\n", 1, divider, "a\n\n«---»\n\nb\n");
        assert_insertion("a\nb\n", 1, divider, "a\n\n«---»\n\nb\n");
        assert_insertion("a\n", 1, divider, "a\n\n«---»\n");
    }

    #[test]
    fn templates_select_the_part_to_fill_in() {
        let table = insert_block("", 0, BlockTemplate::Table);
        assert_eq!(
            table.text,
            "| Column 1 | Column 2 |\n| -------- | -------- |\n|          |          |\n"
        );
        assert_eq!(table.text.get(table.selection), Some("Column 1"));

        let code = insert_block("", 0, BlockTemplate::Code);
        assert_eq!(code.text, "```\n\n```\n");
        assert_eq!(code.selection, 4..4);
    }
}
