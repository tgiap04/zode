//! Reads the result of a formatting command back, to refuse one that would do more than was asked.

use std::collections::BTreeMap;
use std::ops::Range;

use markdown::parser::PARSE_OPTIONS;
use pulldown_cmark::{BrokenLink, CowStr, Event, HeadingLevel, LinkType, Parser, Tag, TagEnd};

use crate::markdown_formatting::{Command, FormatEdit, LinePrefix, selected_lines};

/// What the renderer reads in a text, and where.
pub(crate) type Events<'a> = [(Event<'a>, Range<usize>)];

/// A text as the renderer reads it.
pub(crate) struct Reading<'a> {
    pub events: Vec<(Event<'a>, Range<usize>)>,
    /// What shows the text, in order: everything else only holds these.
    pub leaves: Vec<Leaf>,
    /// The link definitions: label, address and title. No event stands for them.
    definitions: Vec<(String, String, Option<String>)>,
    line_starts: Vec<usize>,
    /// How many list items start on each line.
    items_on_line: Vec<usize>,
    constructs: BTreeMap<Construct, usize>,
    shown: Shown,
}

/// A block that holds text and no other block. The text of an item without a paragraph is one.
pub(crate) struct Leaf {
    pub kind: LeafKind,
    /// From its first character to the end of its text; the underline of a heading is not in it.
    pub range: Range<usize>,
    pub heading: Option<HeadingLevel>,
    quotes: usize,
    footnotes: usize,
    task: Option<bool>,
    /// The lines that the list items around it start on, the outermost first.
    pub items: Vec<usize>,
    /// Its lines as they show, each with the offset it starts at.
    lines: Vec<(usize, String)>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum LeafKind {
    Text,
    Cell,
    Code,
    Html,
    Divider,
    Metadata,
}

/// What must be there as many times after a command as before it.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Construct {
    CodeBlock,
    Table,
    Cell,
    HtmlBlock,
    Divider,
    Metadata,
    FootnoteDefinition,
    Quote,
    Item,
    Link,
    Image,
    Code,
    InlineHtml,
    FootnoteReference,
    Strong,
    Emphasis,
    Strikethrough,
    Superscript,
    Subscript,
}

impl Construct {
    fn of(event: &Event) -> Option<Self> {
        Some(match event {
            Event::Start(tag) => match tag {
                Tag::CodeBlock(_) => Self::CodeBlock,
                Tag::Table(_) => Self::Table,
                Tag::TableCell => Self::Cell,
                Tag::HtmlBlock => Self::HtmlBlock,
                Tag::MetadataBlock(_) => Self::Metadata,
                Tag::FootnoteDefinition(_) => Self::FootnoteDefinition,
                Tag::BlockQuote(_) => Self::Quote,
                Tag::Item => Self::Item,
                Tag::Link { .. } => Self::Link,
                Tag::Image { .. } => Self::Image,
                Tag::Strong => Self::Strong,
                Tag::Emphasis => Self::Emphasis,
                Tag::Strikethrough => Self::Strikethrough,
                Tag::Superscript => Self::Superscript,
                Tag::Subscript => Self::Subscript,
                _ => return None,
            },
            Event::Rule => Self::Divider,
            Event::Code(_) => Self::Code,
            Event::InlineHtml(_) => Self::InlineHtml,
            Event::FootnoteReference(_) => Self::FootnoteReference,
            _ => return None,
        })
    }

    /// What `command` puts around text to format it.
    fn written_by(command: Command) -> Option<Self> {
        match command {
            Command::Wrap("**") => Some(Self::Strong),
            Command::Wrap("_") => Some(Self::Emphasis),
            Command::Wrap("~~") => Some(Self::Strikethrough),
            Command::Wrap("`") => Some(Self::Code),
            Command::Link => Some(Self::Link),
            Command::Wrap(_) | Command::Prefix(_) => None,
        }
    }

    fn ended_by(tag: TagEnd) -> Option<Self> {
        match tag {
            TagEnd::Strong => Some(Self::Strong),
            TagEnd::Emphasis => Some(Self::Emphasis),
            TagEnd::Strikethrough => Some(Self::Strikethrough),
            TagEnd::Link => Some(Self::Link),
            _ => None,
        }
    }

    fn is_inline(self) -> bool {
        self >= Self::Link
    }

    /// Whether `command` is there to add or remove this.
    fn is_changed_by(self, command: Command) -> bool {
        match command {
            // What is written between the backticks is markup only while it is not code.
            Command::Wrap("`") => self.is_inline(),
            Command::Wrap(_) | Command::Link => Self::written_by(command) == Some(self),
            Command::Prefix(prefix) => {
                self == Self::Item || (self == Self::Quote && !prefix.is_list())
            }
        }
    }
}

#[cfg(test)]
thread_local! {
    pub(crate) static READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

impl<'a> Reading<'a> {
    /// Reads `text` as the renderer does. The definition of a reference is most likely in another
    /// block, so none has to be here for the reference to be read as a link. `placeholder` is left
    /// out of the text of the leaves. Nothing for a text that the parser cannot take.
    pub(crate) fn new(text: &'a str, command: Command, placeholder: Option<char>) -> Option<Self> {
        if panics_the_parser(text) {
            return None;
        }
        let any_definition = |link: BrokenLink<'a>| {
            // `[a][b](c)` and `[^a][b]` only hold a reference to `b` if that is defined after all.
            let is_something_else = text
                .get(link.span.end..)
                .is_some_and(|after| after.starts_with('('))
                || text
                    .get(link.span)
                    .is_some_and(|label| label.starts_with("[^"));
            (matches!(link.link_type, LinkType::Reference | LinkType::Collapsed)
                && !is_something_else)
                .then(|| (CowStr::Borrowed(""), CowStr::Borrowed("")))
        };
        #[cfg(test)]
        READS.with(|reads| reads.set(reads.get() + 1));
        let parser =
            Parser::new_with_broken_link_callback(text, PARSE_OPTIONS, Some(any_definition))
                .into_offset_iter();
        let mut definitions = parser
            .reference_definitions()
            .iter()
            .map(|(label, definition)| {
                (
                    label.to_string(),
                    definition.dest.to_string(),
                    definition.title.as_ref().map(ToString::to_string),
                )
            })
            .collect::<Vec<_>>();
        definitions.sort_unstable();
        let events = parser.collect::<Vec<_>>();

        let line_starts = std::iter::once(0)
            .chain(text.match_indices('\n').map(|(at, _)| at + 1))
            .collect::<Vec<_>>();
        let mut items_on_line = vec![0; line_starts.len()];
        let mut constructs = BTreeMap::new();
        for (event, range) in &events {
            if let Some(construct) = Construct::of(event) {
                *constructs.entry(construct).or_insert(0) += 1;
            }
            if matches!(event, Event::Start(Tag::Item))
                && let Some(count) =
                    items_on_line.get_mut(line_at(&line_starts, marker_start(text, range.start)))
            {
                *count += 1;
            }
        }
        let (leaves, shown) = Reader::new(text, &line_starts, command, placeholder).read(&events);
        Some(Self {
            leaves,
            shown,
            events,
            definitions,
            line_starts,
            items_on_line,
            constructs,
        })
    }
}

/// Whether `text` holds a task whose title is a single backslash with an underline below it, on
/// which pulldown-cmark 0.13 slices out of bounds.
fn panics_the_parser(text: &str) -> bool {
    text.match_indices("\\\n").any(|(at, line_end)| {
        let title = text
            .get(..at)
            .unwrap_or_default()
            .trim_end_matches([' ', '\t']);
        let below = text.get(at + line_end.len()..).unwrap_or_default();
        ["[ ]", "[x]", "[X]"]
            .iter()
            .any(|marker| title.ends_with(marker))
            && below
                .trim_start_matches([' ', '\t', '>'])
                .starts_with(['-', '='])
    })
}

/// The index of the line that `offset` is on.
fn line_at(line_starts: &[usize], offset: usize) -> usize {
    line_starts
        .partition_point(|start| *start <= offset)
        .saturating_sub(1)
}

/// Where the marker of the item read at `item_start` is: the parser starts an item that a tab
/// indents at the line break before it.
pub(crate) fn marker_start(text: &str, item_start: usize) -> usize {
    text.get(item_start..).map_or(item_start, |item| {
        text.len() - item.trim_start_matches(['\n', ' ', '\t', '>']).len()
    })
}

/// Goes through what was read in a text to find its leaves, and what each of them shows.
struct Reader<'t> {
    text: &'t str,
    line_starts: &'t [usize],
    /// What the command adds or takes off, when that is a way to format text.
    style: Option<Construct>,
    placeholder: Option<char>,
    leaves: Vec<Leaf>,
    open: Option<Leaf>,
    items: Vec<usize>,
    quotes: usize,
    footnotes: usize,
    breaks_line: bool,
    /// How many formatted stretches the text being read is in.
    styles: usize,
    shown: Shown,
}

/// The characters that show, counted through the whole text without the spaces, so that one keeps
/// its number whatever markup is written around it.
#[derive(Default)]
struct Shown {
    count: usize,
    /// The number of the first character of each piece of text, by its offset.
    numbers: Vec<(usize, usize)>,
    /// Where the formatting that the command is for starts and ends, in turn.
    style_edges: Vec<usize>,
    styles_placeholder: bool,
}

impl Shown {
    /// How many characters show before `offset`.
    fn before(&self, text: &str, offset: usize) -> usize {
        let next = self.numbers.partition_point(|(start, _)| *start <= offset);
        let limit = self
            .numbers
            .get(next)
            .map_or(self.count, |(_, number)| *number);
        let Some((start, number)) = next.checked_sub(1).and_then(|at| self.numbers.get(at)) else {
            return 0;
        };
        let written = text.get(*start..offset).unwrap_or_default();
        let characters = written
            .chars()
            .filter(|character| !character.is_whitespace());
        limit.min(number + characters.count())
    }
}

/// Leaves out every pair of equal edges, which together change nothing.
fn without_pairs(mut edges: Vec<usize>) -> Vec<usize> {
    edges.sort_unstable();
    let mut single = Vec::with_capacity(edges.len());
    for edge in edges {
        if single.last() == Some(&edge) {
            single.pop();
        } else {
            single.push(edge);
        }
    }
    single
}

impl<'t> Reader<'t> {
    fn new(
        text: &'t str,
        line_starts: &'t [usize],
        command: Command,
        placeholder: Option<char>,
    ) -> Self {
        Self {
            text,
            line_starts,
            style: Construct::written_by(command),
            placeholder,
            leaves: Vec::new(),
            open: None,
            items: Vec::new(),
            quotes: 0,
            footnotes: 0,
            breaks_line: true,
            styles: 0,
            shown: Shown::default(),
        }
    }

    fn read(mut self, events: &Events) -> (Vec<Leaf>, Shown) {
        for (event, range) in events {
            if !self.start_leaf(event, range) && !self.enter_or_leave(event, range) {
                self.read_inline(event, range);
            }
        }
        self.leaves.extend(self.open.take());
        self.shown.style_edges = without_pairs(self.shown.style_edges);
        (self.leaves, self.shown)
    }

    fn new_leaf(&self, kind: LeafKind, start: usize) -> Leaf {
        Leaf {
            kind,
            // Its text says where it ends.
            range: start..start,
            heading: None,
            quotes: self.quotes,
            footnotes: self.footnotes,
            task: None,
            items: self.items.clone(),
            lines: Vec::new(),
        }
    }

    fn close_leaf(&mut self) {
        self.leaves.extend(self.open.take());
        self.breaks_line = true;
    }

    fn start_leaf(&mut self, event: &Event, range: &Range<usize>) -> bool {
        let kind = match event {
            Event::Start(Tag::Paragraph | Tag::Heading { .. }) => LeafKind::Text,
            Event::Start(Tag::TableCell) => LeafKind::Cell,
            Event::Start(Tag::CodeBlock(_)) => LeafKind::Code,
            Event::Start(Tag::HtmlBlock) => LeafKind::Html,
            Event::Start(Tag::MetadataBlock(_)) => LeafKind::Metadata,
            Event::Rule => LeafKind::Divider,
            _ => return false,
        };
        self.close_leaf();
        let mut leaf = self.new_leaf(kind, range.start);
        if let Event::Start(Tag::Heading { level, .. }) = event {
            leaf.heading = Some(*level);
        }
        if kind == LeafKind::Divider {
            leaf.range.end = range.end;
            leaf.lines.push((range.start, String::new()));
        }
        self.open = Some(leaf);
        true
    }

    /// Follows the blocks that hold other blocks.
    fn enter_or_leave(&mut self, event: &Event, range: &Range<usize>) -> bool {
        let is_block = match event {
            Event::Start(tag) => matches!(
                tag,
                Tag::BlockQuote(_)
                    | Tag::List(_)
                    | Tag::Item
                    | Tag::FootnoteDefinition(_)
                    | Tag::Table(_)
                    | Tag::TableHead
                    | Tag::TableRow
            ),
            Event::End(tag) => !matches!(
                tag,
                TagEnd::Emphasis
                    | TagEnd::Strong
                    | TagEnd::Strikethrough
                    | TagEnd::Superscript
                    | TagEnd::Subscript
                    | TagEnd::Link
                    | TagEnd::Image
            ),
            _ => false,
        };
        if !is_block {
            return false;
        }
        self.close_leaf();
        match event {
            Event::Start(Tag::BlockQuote(_)) => self.quotes += 1,
            Event::End(TagEnd::BlockQuote(_)) => self.quotes = self.quotes.saturating_sub(1),
            Event::Start(Tag::FootnoteDefinition(_)) => self.footnotes += 1,
            Event::End(TagEnd::FootnoteDefinition) => {
                self.footnotes = self.footnotes.saturating_sub(1)
            }
            Event::Start(Tag::Item) => self.items.push(line_at(
                self.line_starts,
                marker_start(self.text, range.start),
            )),
            Event::End(TagEnd::Item) => {
                self.items.pop();
            }
            _ => {}
        }
        true
    }

    fn read_inline(&mut self, event: &Event, range: &Range<usize>) {
        let leaf = match self.open.take() {
            Some(leaf) => leaf,
            // The text of an item without a paragraph.
            None => self.new_leaf(LeafKind::Text, range.start),
        };
        let as_written = self.style == Some(Construct::Code)
            && matches!(leaf.kind, LeafKind::Text | LeafKind::Cell);
        self.open = Some(leaf);
        if as_written {
            self.read_as_written(event, range);
            return;
        }
        let is_style = |tag: &Event| self.style.is_some() && Construct::of(tag) == self.style;
        match event {
            Event::Start(_) if is_style(event) => self.styles += 1,
            Event::End(tag) if Construct::ended_by(*tag) == self.style => {
                self.styles = self
                    .styles
                    .saturating_sub(usize::from(self.style.is_some()))
            }
            Event::Text(shown)
            | Event::Code(shown)
            | Event::Html(shown)
            | Event::InlineHtml(shown) => self.show(range.start, shown),
            Event::FootnoteReference(label) => self.show(range.start, &format!("[^{label}]")),
            Event::SoftBreak | Event::HardBreak => self.breaks_line = true,
            _ => {}
        }
        if let Some(leaf) = &mut self.open {
            leaf.range.end = leaf.range.end.max(range.end);
            if let Event::TaskListMarker(done) = event {
                leaf.task = Some(*done);
            }
        }
    }

    /// For the command that makes text show as it is written, markup and all, or no longer.
    fn read_as_written(&mut self, event: &Event, range: &Range<usize>) {
        if let Some(leaf) = &mut self.open
            && leaf.lines.is_empty()
            && leaf.range.is_empty()
        {
            // The hashes of a heading are not part of its text.
            leaf.range.end = range.start;
        }
        // The markup between two pieces of text is in no event of its own.
        match event {
            Event::Start(_) => return,
            Event::End(_) => {}
            _ => self.show_written(range.start),
        }
        match event {
            Event::SoftBreak | Event::HardBreak => self.breaks_line = true,
            Event::Code(_) => {
                let source = self.text.get(range.clone()).unwrap_or_default();
                let backticks = source.len() - source.trim_start_matches('`').len();
                self.go_on_from(range.start + backticks);
                self.styles += 1;
                self.show_written(range.end - backticks);
                self.styles -= 1;
            }
            _ => self.show_written(range.end),
        }
        self.go_on_from(range.end);
    }

    fn go_on_from(&mut self, offset: usize) {
        if let Some(leaf) = &mut self.open {
            leaf.range.end = leaf.range.end.max(offset);
        }
    }

    /// Shows what is written from the end of the leaf to `until`, less the space in it: code has
    /// some of its own.
    fn show_written(&mut self, until: usize) {
        let start = self.open.as_ref().map_or(until, |leaf| leaf.range.end);
        let Some(source) = self.text.get(start..until) else {
            return;
        };
        let mut offset = start;
        for (index, line) in source.split('\n').enumerate() {
            // The quote markers in front of a line are inside of code that goes on over it.
            let skipped = if index > 0 {
                self.breaks_line = true;
                line.len() - line.trim_start_matches([' ', '\t', '>']).len()
            } else {
                0
            };
            let written = line.get(skipped..).unwrap_or_default();
            self.show(offset + skipped, &written.replace(char::is_whitespace, ""));
            offset += line.len() + 1;
        }
        self.go_on_from(until);
    }

    /// Adds `text`, written at `offset`, to what the open leaf shows.
    fn show(&mut self, offset: usize, text: &str) {
        let Some(leaf) = &mut self.open else {
            return;
        };
        if std::mem::take(&mut self.breaks_line) || leaf.lines.is_empty() {
            leaf.lines.push((offset, String::new()));
        }
        let Some((_, line)) = leaf.lines.last_mut() else {
            return;
        };
        let first = self.shown.count;
        self.shown.numbers.push((offset, first));
        for character in text.chars() {
            if Some(character) == self.placeholder {
                self.shown.styles_placeholder = self.styles > 0;
                continue;
            }
            // As it was typed: which way a quote curls depends on what is next to it.
            let typed = match character {
                '“' | '”' => "\"",
                '‘' | '’' => "'",
                '–' => "--",
                '—' => "---",
                '…' => "...",
                _ => {
                    line.push(character);
                    self.shown.count += usize::from(!character.is_whitespace());
                    continue;
                }
            };
            line.push_str(typed);
            self.shown.count += typed.len();
        }
        if self.styles > 0 {
            self.shown.style_edges.extend([first, self.shown.count]);
        }
    }
}

/// Whether a command that formats text did so to the selection, all of it or none, and to nothing
/// that its `edits` are not around.
fn formats_the_selection(
    text: &str,
    selection: &Range<usize>,
    before: &Shown,
    after: &Shown,
    edits: &[(Range<usize>, String)],
) -> bool {
    let changed = without_pairs([before.style_edges.as_slice(), &after.style_edges].concat());
    let (Some(first), Some(last)) = (changed.first(), changed.last()) else {
        // Of code that holds only spaces nothing shows.
        let takes_off = matches!(edits, [(opening, _), (closing, _)]
            if before.before(text, opening.start) == before.before(text, closing.end));
        return after.styles_placeholder || takes_off;
    };
    let (Some((opening, _)), Some((closing, _))) = (edits.first(), edits.last()) else {
        return false;
    };
    let selected = before.before(text, selection.start)..before.before(text, selection.end);
    let on_the_selection = changed.chunks_exact(2).any(|stretch| match stretch {
        [start, end] if selected.is_empty() => *start <= selected.start && selected.start <= *end,
        [start, end] => *start < selected.end && selected.start < *end,
        _ => false,
    });
    on_the_selection
        && before.before(text, opening.start) <= *first
        && *last <= before.before(text, closing.end)
        && !after
            .style_edges
            .iter()
            .any(|edge| selected.start < *edge && *edge < selected.end)
}

/// A word, or what is compared as one: the whole of a code block, and a divider.
struct Token<'a> {
    text: &'a str,
    leaf: usize,
    offset: usize,
}

fn tokens<'a>(leaves: &'a [Leaf]) -> impl Iterator<Item = Token<'a>> {
    leaves.iter().enumerate().flat_map(|(leaf, content)| {
        let whole = matches!(content.kind, LeafKind::Code | LeafKind::Divider);
        content.lines.iter().flat_map(move |(offset, line)| {
            let words = (!whole).then(|| line.split_whitespace());
            words
                .into_iter()
                .flatten()
                .chain(whole.then(|| line.trim_end_matches('\n')))
                .map(move |text| Token {
                    text,
                    leaf,
                    offset: *offset,
                })
        })
    })
}

/// A character that is nowhere in `text`, to stand for what the user has yet to type.
pub(crate) fn unused_character(text: &str) -> char {
    ('\u{e000}'..='\u{f8ff}')
        .find(|character| !text.contains(*character))
        .unwrap_or('\u{e000}')
}

/// The `text` with the `edits` applied, unless they are out of order or cut a character.
pub(crate) fn with_edits(text: &str, edits: &[(Range<usize>, String)]) -> Option<String> {
    let mut result = String::with_capacity(text.len());
    let mut copied = 0;
    for (range, replacement) in edits {
        result.push_str(text.get(copied..range.start)?);
        text.get(range.clone())?;
        result.push_str(replacement);
        copied = range.end;
    }
    result.push_str(text.get(copied..)?);
    Some(result)
}

/// Whether `format` does to `text`, which was read as `before`, only what `command` is for. `block`
/// is the part of the text being edited; the rest is what the caller knows to be around it.
///
/// Three things have to hold: nothing appears or disappears that the command is not for, no text is
/// joined, split or swallowed, and nesting changes only where and how the command says.
pub(crate) fn does_only_what_was_asked(
    command: Command,
    text: &str,
    block: &Range<usize>,
    selection: &Range<usize>,
    before: &Reading,
    format: &FormatEdit,
) -> bool {
    let edits = format.edits.as_slice();
    if edits
        .iter()
        .any(|(range, _)| range.start < block.start || block.end < range.end)
    {
        return false;
    }
    let Some(mut result) = with_edits(text, edits) else {
        return false;
    };
    let placeholder = unused_character(text);
    if let Some(typed) = left_to_type(command, text, selection, format) {
        if result.get(typed.clone()).is_none() {
            return false;
        }
        result.replace_range(typed, placeholder.encode_utf8(&mut [0; 4]));
    }
    let Some(after) = Reading::new(&result, command, Some(placeholder)) else {
        return false;
    };
    has_the_same_constructs(command, before, &after)
        && match Construct::written_by(command) {
            Some(Construct::Code) => keeps_the_markup_around(text, &result, before, &after, edits),
            _ => true,
        }
        && (matches!(command, Command::Prefix(_))
            || formats_the_selection(text, selection, &before.shown, &after.shown, edits))
        && Comparison::new(command, text, selection, before, &after, edits)
            .is_some_and(|comparison| comparison.keeps_text_and_nesting())
}

/// The part of the edited text that a command at a bare cursor leaves to the user to fill in.
fn left_to_type(
    command: Command,
    text: &str,
    selection: &Range<usize>,
    format: &FormatEdit,
) -> Option<Range<usize>> {
    if !selection.is_empty() {
        return None;
    }
    let cursor = format.selection.start..format.selection.start;
    let inserted = match format.edits.as_slice() {
        [(range, inserted)] if range.is_empty() => Some((range.start, inserted)),
        _ => None,
    };
    match command {
        Command::Wrap(_) => inserted.map(|_| cursor),
        Command::Link => {
            let (at, link) = inserted?;
            Some(at + 1..at + link.find(']')?)
        }
        Command::Prefix(_) => text
            .get(selected_lines(text, selection))?
            .trim_start_matches([' ', '\t', '>'])
            .is_empty()
            .then_some(cursor),
    }
}

fn has_the_same_constructs(command: Command, before: &Reading, after: &Reading) -> bool {
    let others = |reading: &Reading| {
        let mut others = reading.constructs.clone();
        others.retain(|construct, _| !construct.is_changed_by(command));
        others
    };
    before.definitions == after.definitions && others(before) == others(after)
}

/// Whether there is as much markup as before outside of what became code or was code.
fn keeps_the_markup_around(
    text: &str,
    result: &str,
    before: &Reading,
    after: &Reading,
    edits: &[(Range<usize>, String)],
) -> bool {
    let (Some((first, _)), Some((last, _))) = (edits.first(), edits.last()) else {
        return true;
    };
    let around = |reading: &Reading, inside: Range<usize>| {
        let mut around = BTreeMap::new();
        for (event, range) in &reading.events {
            let construct = Construct::of(event)
                .filter(|construct| construct.is_inline() && *construct != Construct::Code);
            if let Some(construct) = construct
                && !(inside.start <= range.start && range.end <= inside.end)
            {
                *around.entry(construct).or_insert(0usize) += 1;
            }
        }
        around
    };
    let end_after = (last.end + result.len()).saturating_sub(text.len());
    around(before, first.start..last.end) == around(after, first.start..end_after)
}

/// Two readings of a text, before and after the edits of a command.
struct Comparison<'a> {
    command: Command,
    before: &'a Reading<'a>,
    after: &'a Reading<'a>,
    /// The lines of the text before that the command is for.
    acted: Range<usize>,
    /// Which line each line became, unless it was taken out.
    became: Vec<Option<usize>>,
    /// Whether a line of the text after has an item where there was none.
    has_new_item: Vec<bool>,
}

impl<'a> Comparison<'a> {
    /// Nothing when the items that came or went are not the command's own.
    fn new(
        command: Command,
        text: &str,
        selection: &Range<usize>,
        before: &'a Reading<'a>,
        after: &'a Reading<'a>,
        edits: &[(Range<usize>, String)],
    ) -> Option<Self> {
        let mut comparison = Self {
            command,
            before,
            after,
            acted: acted_lines(command, text, selection, &before.line_starts),
            became: lines_after(text, &before.line_starts, edits),
            has_new_item: vec![false; after.line_starts.len()],
        };
        let mut accounted_for = 0;
        let mut takes_items = None;
        for (line, was) in before.items_on_line.iter().enumerate() {
            let is = comparison.items_after(line);
            accounted_for += is;
            let may_change = match command {
                Command::Prefix(_) => comparison.acted.contains(&line),
                Command::Wrap(_) | Command::Link => false,
            };
            if *was > 0 {
                let takes_one = is + 1 == *was;
                if is != *was && !(may_change && takes_one) {
                    return None;
                }
                // A list comes off as a whole, or not at all.
                let uniform = matches!(command, Command::Prefix(prefix) if prefix.is_list());
                if may_change && uniform && *takes_items.get_or_insert(takes_one) != takes_one {
                    return None;
                }
            } else if is > 0 {
                let adds = matches!(command, Command::Prefix(prefix) if prefix.is_list());
                if !may_change || !adds || is > 1 {
                    return None;
                }
                let became = comparison.became.get(line).copied().flatten()?;
                *comparison.has_new_item.get_mut(became)? = true;
            }
        }
        let adds_items = comparison.has_new_item.contains(&true);
        let consistent = !(adds_items && takes_items == Some(true));
        (consistent && accounted_for == after.items_on_line.iter().sum::<usize>())
            .then_some(comparison)
    }

    /// How many items start now on what `line` became.
    fn items_after(&self, line: usize) -> usize {
        self.became
            .get(line)
            .copied()
            .flatten()
            .and_then(|line| self.after.items_on_line.get(line))
            .copied()
            .unwrap_or(0)
    }

    fn is_acted_on(&self, offset: usize) -> bool {
        self.acted
            .contains(&line_at(&self.before.line_starts, offset))
    }

    fn keeps_text_and_nesting(&self) -> bool {
        let mut after = tokens(&self.after.leaves);
        let mut previous: Option<(Token, Token)> = None;
        for was in tokens(&self.before.leaves) {
            let Some(is) = after.next().filter(|is| is.text == was.text) else {
                return false;
            };
            let apart = previous
                .as_ref()
                .map(|(before, after)| (before.leaf != was.leaf, after.leaf != is.leaf));
            if let Some((previous, _)) = &previous {
                let kept = match apart {
                    Some((true, false)) => self.may_join(previous, &was),
                    Some((false, true)) => self.may_split(previous, &was),
                    _ => true,
                };
                if !kept {
                    return false;
                }
            }
            if apart != Some((false, false)) && !self.keeps_nesting(was.leaf, is.leaf) {
                return false;
            }
            previous = Some((was, is));
        }
        after.next().is_none()
    }

    /// The text of items whose markers are taken off together runs together.
    fn may_join(&self, first: &Token, second: &Token) -> bool {
        matches!(self.command, Command::Prefix(_))
            && [first, second].into_iter().all(|token| {
                self.is_acted_on(token.offset)
                    && self.before.leaves.get(token.leaf).is_some_and(|leaf| {
                        leaf.kind == LeafKind::Text
                            && leaf.heading.is_none()
                            && leaf.items.iter().any(|line| self.acted.contains(line))
                    })
            })
    }

    /// A line that gets a marker of its own leaves the paragraph it was in.
    fn may_split(&self, first: &Token, second: &Token) -> bool {
        matches!(self.command, Command::Prefix(_))
            && (self.is_acted_on(first.offset) || self.is_acted_on(second.offset))
    }

    fn keeps_nesting(&self, before: usize, after: usize) -> bool {
        let Some((was, is)) = self
            .before
            .leaves
            .get(before)
            .zip(self.after.leaves.get(after))
        else {
            return false;
        };
        let prefix = match self.command {
            Command::Prefix(prefix)
                if was
                    .lines
                    .iter()
                    .any(|(offset, _)| self.is_acted_on(*offset)) =>
            {
                Some(prefix)
            }
            _ => None,
        };
        let quotes_kept = match prefix {
            Some(LinePrefix::Quote) => was.quotes.abs_diff(is.quotes) <= 1,
            Some(LinePrefix::Body | LinePrefix::Heading(_)) => {
                is.quotes == was.quotes || is.quotes + 1 == was.quotes
            }
            _ => is.quotes == was.quotes,
        };
        let heading_kept = is.heading == was.heading
            || match (prefix, is.heading) {
                (Some(_), None) => true,
                (Some(LinePrefix::Heading(level)), Some(heading)) => {
                    heading as usize == usize::from(level)
                }
                _ => false,
            };
        was.kind == is.kind
            && was.footnotes == is.footnotes
            && quotes_kept
            && heading_kept
            && (prefix.is_some() || was.task == is.task)
            && self.keeps_items(was, is, prefix.is_some())
    }

    /// Whether the items around a leaf are those it was in, less the markers taken off, and for one
    /// that is `acted_on` with those that were put on.
    fn keeps_items(&self, was: &Leaf, is: &Leaf, acted_on: bool) -> bool {
        let is_new = |line: &usize| self.has_new_item.get(*line).copied().unwrap_or(false);
        // A line that only ran on into an item has become one next to it.
        if acted_on && is.items.last().is_some_and(is_new) && is.items.len() >= was.items.len() {
            return true;
        }
        let mut kept = 0;
        for around in was.items.chunk_by(|first, second| first == second) {
            let Some(line) = around.first() else {
                continue;
            };
            let total = self.before.items_on_line.get(*line).copied().unwrap_or(0);
            let taken = total.saturating_sub(self.items_after(*line));
            let became = self.became.get(*line).copied().flatten();
            let now = is
                .items
                .iter()
                .filter(|line| Some(**line) == became)
                .count();
            if now + taken != around.len() {
                return false;
            }
            kept += now;
        }
        let added = is.items.iter().filter(|line| is_new(line)).count();
        kept + added == is.items.len() && (added == 0 || acted_on)
    }
}

/// The lines `command` is for, by index.
fn acted_lines(
    command: Command,
    text: &str,
    selection: &Range<usize>,
    line_starts: &[usize],
) -> Range<usize> {
    if !matches!(command, Command::Prefix(_)) {
        return 0..0;
    }
    let selected = selected_lines(text, selection);
    let first = line_at(line_starts, selected.start);
    let last = line_at(line_starts, selected.end);
    // Text right below a blank line runs on into whatever is started there.
    let starts_on_a_blank_line = selection.is_empty()
        && text
            .get(selected)
            .is_some_and(|line| line.trim_start_matches(['>', ' ', '\t']).is_empty());
    first..last + if starts_on_a_blank_line { 2 } else { 1 }
}

/// Which line each line of `text` becomes with the `edits`, or none for one that is taken out.
fn lines_after(
    text: &str,
    line_starts: &[usize],
    edits: &[(Range<usize>, String)],
) -> Vec<Option<usize>> {
    let breaks = |text: &str| text.matches('\n').count();
    let mut edits = edits.iter().peekable();
    let mut added = 0;
    let mut removed = 0;
    let mut replaced = 0..0;
    line_starts
        .iter()
        .enumerate()
        .map(|(line, start)| {
            while let Some((range, replacement)) = edits.next_if(|(range, _)| range.start <= *start)
            {
                added += breaks(replacement);
                removed += text.get(range.clone()).map_or(0, breaks);
                if !range.is_empty() {
                    replaced = range.clone();
                }
            }
            let line_break = start.checked_sub(1);
            if line_break.is_some_and(|at| replaced.contains(&at)) {
                return None;
            }
            (line + added).checked_sub(removed)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use LinePrefix::*;

    const BOLD: Command = Command::Wrap("**");
    const CODE: Command = Command::Wrap("`");

    /// What the guard says to replacing, in `input`, each of some pieces of text by another. `«»`
    /// marks the selection. Gives first whether it finds the same constructs before and after.
    fn verdict(command: Command, input: &str, replacements: &[(&str, &str)]) -> (bool, bool) {
        let start = input.find('«').expect("a selection start");
        let end = input.find('»').expect("a selection end") - '«'.len_utf8();
        let text = input.replace(['«', '»'], "");
        let mut from = 0;
        let edits = replacements
            .iter()
            .map(|(old, new)| {
                let at = from + text[from..].find(old).expect("the text to replace");
                from = at + old.len();
                (at..from, new.to_string())
            })
            .collect::<Vec<_>>();
        let result = with_edits(&text, &edits).expect("edits in order");
        let before = Reading::new(&text, command, None).expect("a text to parse");
        let after = Reading::new(&result, command, None).expect("a text to parse");
        let format = FormatEdit {
            edits,
            selection: start..start,
        };
        (
            has_the_same_constructs(command, &before, &after),
            does_only_what_was_asked(
                command,
                &text,
                &(0..text.len()),
                &(start..end),
                &before,
                &format,
            ),
        )
    }

    #[test]
    fn refuses_what_makes_a_construct_appear_or_disappear() {
        for (command, input, replacements) in [
            // A code block, a table, an HTML block, a divider and the two kinds of definition.
            (Command::Prefix(Body), "đ\n\n«# b»", [("# b", "    b")]),
            (
                Command::Prefix(Heading(1)),
                "«| a |»\n|---|\n| 1 |",
                [("| a |", "# | a |")],
            ),
            (Command::Prefix(Body), "«# <div>»", [("# ", "")]),
            (Command::Prefix(Body), "«- đ»\n---", [("- ", "")]),
            (Command::Prefix(Body), "«# đ»\n[d]: u", [("# ", "")]),
            (
                Command::Prefix(Heading(1)),
                "«[^1]: đ»",
                [("[^1]", "# [^1]")],
            ),
            // A link, an image, inline code, inline HTML and a footnote reference.
            (BOLD, "«[l]»(u)", [("[l]", "**[l]**")]),
            (BOLD, "!«[i](p)»", [("[i](p)", "**[i](p)**")]),
            (BOLD, "a `«k»`", [("`k`", "**k**")]),
            (BOLD, "<«b»>t</b>", [("b", "**b**")]),
            (BOLD, "«[^1]» a\n\n[^1]: b", [("[^1]", "**\\[^1]**")]),
        ] {
            let verdict = verdict(command, input, &replacements);
            assert_eq!(verdict, (false, false), "{command:?} on {input:?}");
        }
    }

    #[test]
    fn refuses_what_joins_splits_or_swallows_text() {
        for (command, input, replacements) in [
            (Command::Prefix(Body), "«# đ»\nb", [("# ", "")]),
            (Command::Prefix(Quote), "đ\n\n«b»", [("đ\n\nb", "đ\nb")]),
            (BOLD, "a «b» c", [("b", "\n\n**b**")]),
            (BOLD, "a «b» c", [("b c", "**b**")]),
            (BOLD, "a «b» c", [("b", "**bb**")]),
            (CODE, "a «b» c", [("b c", "`b`")]),
            (Command::Prefix(Heading(2)), "«đ»", [("đ", "## đ đ")]),
        ] {
            let verdict = verdict(command, input, &replacements);
            assert_eq!(verdict, (true, false), "{command:?} on {input:?}");
        }
    }

    #[test]
    fn refuses_what_moves_text_in_or_out_of_something() {
        let rows: [(Command, &str, &[(&str, &str)]); 9] = [
            // Quotes.
            (
                Command::Prefix(Bullet),
                "> a\n\n«b»",
                &[("> a", "a"), ("b", "> b")],
            ),
            (Command::Prefix(Quote), "«a»", &[("a", "> > a")]),
            (BOLD, "> a\n\n«b»", &[("> a", "a"), ("b", "> **b**")]),
            // Items: one that is not selected, some of those that are, and what is under one.
            (Command::Prefix(Bullet), "«a»\n\nb", &[("b", "- b")]),
            (Command::Prefix(Bullet), "«- a\n- b»", &[("- a", "a\n")]),
            (
                Command::Prefix(Numbered),
                "«- a»\n- b\n  - c",
                &[("- a", "1. a"), ("  - c", "- c")],
            ),
            // Headings: another line, another level, and by a command that is for none.
            (Command::Prefix(Heading(2)), "«a»\n\nb", &[("b", "## b")]),
            (Command::Prefix(Heading(2)), "«a»", &[("a", "# a")]),
            (Command::Prefix(Bullet), "«a»", &[("a", "- # a")]),
        ];
        for (command, input, replacements) in rows {
            let (_, allowed) = verdict(command, input, replacements);
            assert!(!allowed, "{command:?} on {input:?}");
        }
    }

    #[test]
    fn refuses_a_style_or_link_on_other_text_than_the_selection() {
        for (command, input, replacements) in [
            (BOLD, "«a» b", [("a b", "a **b**")]),
            (BOLD, "«a b»", [("a b", "**a** b")]),
            (BOLD, "«a»", [("a", "_a_")]),
            (CODE, "**«a»**", [("a", "`` ` ``")]),
            (Command::Link, "[«l»](u)", [("l", "[l](url)")]),
        ] {
            let (_, allowed) = verdict(command, input, &replacements);
            assert!(!allowed, "{command:?} on {input:?}");
        }
    }

    #[test]
    fn lets_what_was_asked_through() {
        let rows: [(Command, &str, &[(&str, &str)]); 14] = [
            (BOLD, "a «đ» c", &[("đ", "**đ**")]),
            (BOLD, "a **«đ»** c", &[("**đ**", "đ")]),
            (BOLD, "«a\n\nb»", &[("a", "**a**"), ("b", "**b**")]),
            (CODE, "a «**b**» c", &[("**b**", "`**b**`")]),
            (Command::Link, "«a» `k`", &[("a", "[a](url)")]),
            (Command::Link, "[«a»](u)", &[("[a](u)", "a")]),
            (Command::Prefix(Heading(2)), "a\n\n«b»", &[("b", "## b")]),
            (Command::Prefix(Body), "«# đ»\nb", &[("# đ", "đ\n")]),
            (Command::Prefix(Bullet), "> «đ»", &[("đ", "- đ")]),
            (
                Command::Prefix(Bullet),
                "«a\nb»",
                &[("a", "- a"), ("b", "- b")],
            ),
            (Command::Prefix(Task), "«- a»\n- b", &[("- ", "- [ ] ")]),
            (
                Command::Prefix(Bullet),
                "- a\n«- b»\n  - c",
                &[("- b", "\nb\n"), ("  - c", "- c")],
            ),
            (Command::Prefix(Quote), "«# a»\n\nb", &[("# a", "> a")]),
            (Command::Prefix(Body), "«> a»\n\nb", &[("> ", "")]),
        ];
        for (command, input, replacements) in rows {
            let verdict = verdict(command, input, replacements);
            assert_eq!(verdict, (true, true), "{command:?} on {input:?}");
        }
    }

    #[test]
    fn refuses_an_edit_outside_of_the_block() {
        let text = "a\n\nb";
        let format = FormatEdit {
            edits: vec![(3..3, "# ".to_string())],
            selection: 5..5,
        };
        let command = Command::Prefix(Heading(1));
        let reading = Reading::new(text, command, None).expect("a text to parse");
        let allowed =
            |block| does_only_what_was_asked(command, text, &block, &(3..4), &reading, &format);
        assert!(allowed(3..4));
        assert!(!allowed(0..1));
    }

    #[test]
    fn a_text_that_the_parser_cannot_take_is_not_given_to_it() {
        for text in ["- [ ] \\\n  -", "> * [x] \\\n>   ==="] {
            assert!(Reading::new(text, BOLD, None).is_none(), "{text:?}");
        }
        assert!(Reading::new("- [ ] a\\\n  ---", BOLD, None).is_some());
    }
}
