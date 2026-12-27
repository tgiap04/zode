//! What the slash menu offers, and which part of the typed text asks for it.

use i18n::{mark, translate};
use markdown::parser::PARSE_OPTIONS;
use pulldown_cmark::{Event, Parser, Tag};

use crate::markdown_formatting::{BlockTemplate, LinePrefix};
use crate::markdown_toolbar::ToolbarCommand;

pub(crate) struct SlashCommand {
    pub(crate) id: &'static str,
    pub(crate) label: &'static str,
    aliases: &'static [&'static str],
    pub(crate) command: ToolbarCommand,
}

const fn command(
    id: &'static str,
    label: &'static str,
    aliases: &'static [&'static str],
    command: ToolbarCommand,
) -> SlashCommand {
    SlashCommand {
        id,
        label,
        aliases,
        command,
    }
}

const fn prefix(prefix: LinePrefix) -> ToolbarCommand {
    ToolbarCommand::Prefix(prefix)
}

const fn template(template: BlockTemplate) -> ToolbarCommand {
    ToolbarCommand::Insert(template)
}

pub(crate) const SLASH_COMMANDS: [SlashCommand; 20] = [
    command(
        "body",
        mark("Paragraph"),
        &["plain", "body text"],
        prefix(LinePrefix::Body),
    ),
    command(
        "heading-1",
        mark("Heading 1"),
        &["h1", "title"],
        prefix(LinePrefix::Heading(1)),
    ),
    command(
        "heading-2",
        mark("Heading 2"),
        &["h2"],
        prefix(LinePrefix::Heading(2)),
    ),
    command(
        "heading-3",
        mark("Heading 3"),
        &["h3"],
        prefix(LinePrefix::Heading(3)),
    ),
    command(
        "heading-4",
        mark("Heading 4"),
        &["h4"],
        prefix(LinePrefix::Heading(4)),
    ),
    command(
        "heading-5",
        mark("Heading 5"),
        &["h5"],
        prefix(LinePrefix::Heading(5)),
    ),
    command(
        "bullet-list",
        mark("Bullet List"),
        &["ul", "bulleted"],
        prefix(LinePrefix::Bullet),
    ),
    command(
        "numbered-list",
        mark("Numbered List"),
        &["ol", "ordered"],
        prefix(LinePrefix::Numbered),
    ),
    command(
        "task-list",
        mark("Task List"),
        &["todo", "check list", "checkbox"],
        prefix(LinePrefix::Task),
    ),
    command(
        "quote",
        mark("Quote"),
        &["blockquote"],
        prefix(LinePrefix::Quote),
    ),
    command("bold", mark("Bold"), &["strong"], ToolbarCommand::Bold),
    command(
        "italic",
        mark("Italic"),
        &["emphasis"],
        ToolbarCommand::Italic,
    ),
    command(
        "strikethrough",
        mark("Strikethrough"),
        &[],
        ToolbarCommand::Strikethrough,
    ),
    command("code", mark("Inline Code"), &[], ToolbarCommand::InlineCode),
    command("link", mark("Link"), &["url"], ToolbarCommand::Link),
    command(
        "code-block",
        mark("Code Block"),
        &["snippet", "fence"],
        template(BlockTemplate::Code),
    ),
    command(
        "table",
        mark("Table"),
        &["grid", "columns", "rows"],
        template(BlockTemplate::Table),
    ),
    command(
        "divider",
        mark("Divider"),
        &["rule", "hr"],
        template(BlockTemplate::Divider),
    ),
    command(
        "mermaid",
        mark("Mermaid Diagram"),
        &["diagram", "flowchart", "chart", "graph"],
        template(BlockTemplate::Mermaid),
    ),
    command(
        "image",
        mark("Image"),
        &["picture", "photo"],
        ToolbarCommand::Image,
    ),
];

/// The commands whose name or another word for it holds `query`, whatever the case.
pub(crate) fn matching_commands(query: &str) -> Vec<&'static SlashCommand> {
    let query = query.to_lowercase();
    SLASH_COMMANDS
        .iter()
        .filter(|command| {
            command.label.to_lowercase().contains(&query)
                || translate(command.label).to_lowercase().contains(&query)
                || command.aliases.iter().any(|alias| alias.contains(&query))
        })
        .collect()
}

/// Where the `/` is and what follows it, when the line up to `caret` holds nothing else and
/// nothing stands after the cursor.
pub(crate) fn slash_query(text: &str, caret: usize) -> Option<(usize, &str)> {
    let before = text.get(..caret)?;
    let line = before.rsplit('\n').next()?;
    let typed = line.trim_start_matches([' ', '\t']);
    let query = typed.strip_prefix('/')?;
    let rest = text.get(caret..)?.split('\n').next()?;
    (query
        .chars()
        .all(|character| character.is_alphanumeric() || character == '-')
        && rest.trim().is_empty())
    .then(|| (caret - typed.len(), query))
}

/// Whether what is at `offset` of `text` is read as it is written: code, HTML or a table.
pub(crate) fn is_in_code(text: &str, offset: usize) -> bool {
    Parser::new_ext(text, PARSE_OPTIONS)
        .into_offset_iter()
        .any(|(event, range)| {
            let block = match event {
                Event::Code(_) => false,
                Event::Start(Tag::CodeBlock(_) | Tag::HtmlBlock | Tag::Table(_)) => true,
                _ => return false,
            };
            // Right before inline code is still outside it: what goes there stays text.
            let after_its_start = if block {
                range.start <= offset
            } else {
                range.start < offset
            };
            // The end of a block's last line is still in it, the start of the line after is not.
            let at_its_end = block
                && offset == range.end
                && !text
                    .get(..range.end)
                    .is_some_and(|before| before.ends_with('\n'));
            after_its_start && (offset < range.end || at_its_end)
        })
}
