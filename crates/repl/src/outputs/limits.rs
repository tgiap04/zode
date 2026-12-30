//! What the outputs and the Markdown of a notebook may cost to show.
//!
//! A saved notebook comes from anyone, and a few bytes of it can ask for
//! gigabytes of pixels, for elements nested deeper than the stack, or for more
//! elements than a frame has time to lay out. What comes from a file is measured
//! against the limits below before it is built, in time in proportion to its
//! length. Every limit on one output comes with a budget for all of them, because
//! many small outputs cost what one large output costs.
//!
//! What a kernel sends while it runs, and what the user types, is guarded against
//! a crash and against text that never stops, and nothing else: it is shown as an
//! editor's REPL always showed it.

use std::{
    collections::HashSet,
    io::Cursor,
    panic::{AssertUnwindSafe, catch_unwind},
};

use base64::{Engine as _, prelude::BASE64_STANDARD};
use image::{
    AnimationDecoder as _, ImageFormat, ImageReader,
    codecs::{gif::GifDecoder, webp::WebPDecoder},
};
use markdown::{DataImages, parser::PARSE_OPTIONS};
use pulldown_cmark::{CowStr, Event, Parser, Tag};

/// Text of one output or of one Markdown cell, in bytes. A terminal draws the last
/// screen of its text only, so that reading more of it than this changes nothing
/// that is seen; drawn outside a terminal, this much takes half of `DRAWN_BUDGET`.
pub(crate) const MAX_TEXT_LENGTH: usize = 1024 * 1024;

/// The most that is kept of what a running kernel printed in one output, in bytes.
/// Far above what is drawn or scrolled through, as all that is kept is also what
/// gets saved and copied.
pub(crate) const MAX_STREAM_TEXT_LENGTH: usize = 8 * MAX_TEXT_LENGTH;

/// Tags in the HTML of one output. The conversion takes time with the square of
/// how deep tags are nested, and nothing nests deeper than there are tags: at this
/// count the worst HTML takes 0.11 s, and twice as many four times as long. A
/// table of 100 rows by 20 columns has 4,454, and no table within `DRAWN_BUDGET`
/// has more than this.
const MAX_HTML_TAGS: usize = 8_192;

/// Elements that the HTML parser may add by itself, to repeat formatting tags
/// left open in every element that follows. Each takes about 250 bytes.
const MAX_REPEATED_FORMATTING: usize = 200_000;

/// Tags of Markdown inside each other, of any kind, as its parser reports them.
/// Drawing recurses for each: on a thread with a stack of 2 MiB an unoptimized
/// build draws 180 of them and overflows before 240, with footnotes inside list
/// items, which take the most. What people write stays under twenty.
const MAX_MARKDOWN_DEPTH: usize = 64;

/// What one cell may draw, in units of about a microsecond of a frame in an
/// optimized build on an Apple M1 Pro. A cell lays out all of itself for every
/// frame, in sight or not, so that this keeps a frame under 50 ms. The costs
/// below are what each thing was measured to take, rounded up.
const DRAWN_BUDGET: usize = 48_000;

/// An output whatever is in it. An image takes half of this, and a line that
/// stands in for an output all of it.
pub(crate) const COST_OF_OUTPUT: usize = 12;

/// The name and the value of an error, above its traceback.
pub(crate) const COST_OF_ERROR: usize = 36;

/// A paragraph, a list item, a table cell or a check box of Markdown. The cell of
/// a table and an item of a list take the most, 15 to 17 units with their text.
const COST_OF_MARKDOWN_BLOCK: usize = 18;

/// A block of code in Markdown, which takes 32 units with one line in it.
const COST_OF_MARKDOWN_CODE_BLOCK: usize = 36;

/// A piece of text inside a block of Markdown, or a mark that styles one. They
/// take a quarter of this, and a line break written with a backslash 0.8.
const COST_OF_MARKDOWN_INLINE: usize = 1;

/// A line of a JSON tree that cannot be opened. One that can takes as much as
/// several of them, which the tree knows.
const COST_OF_JSON_ENTRY: usize = 14;

/// A cell of a data table: 5 units, and 7 in a table of one column.
const COST_OF_TABLE_CELL: usize = 8;

/// A row of a terminal, a run of text in one style, and a rectangle that it
/// fills: 4, 0.3 and 0.4 units.
const COST_OF_TERMINAL_ROW: usize = 5;
const COST_OF_TERMINAL_RUN: usize = 1;
const COST_OF_TERMINAL_RECTANGLE: usize = 1;

/// A cell of a terminal with a background of its own: the renderer reads each.
const COST_OF_COLOURED_CELL: usize = 3;

/// The renderer then compares every run of such cells in one colour with every
/// other run, and does so again if two of them join. A screen of 4,064 runs
/// takes 53 ms for both, which is 310 pairs for a unit: counted as fewer, so
/// that the most runs a cell has room for, 2,812, take 38 ms.
const PAIRS_OF_COLOURED_RUNS_FOR_ONE_UNIT: usize = 200;

/// Bytes of text in a terminal that take one unit: ideographs take the most.
const TERMINAL_BYTES_FOR_ONE_UNIT: usize = 8;

/// Bytes of text outside a terminal that take one unit, when they come in lines
/// of a few words.
const TEXT_BYTES_FOR_ONE_UNIT: usize = 40;

/// Memory of one decoded image, in bytes: room for a screenshot of an 8K screen.
const MAX_IMAGE_BYTES: u64 = 128 * 1024 * 1024;

/// The longest side a graphics card can draw, in pixels.
const MAX_IMAGE_SIDE: u32 = 16_384;

/// Decoded bytes for each encoded one that no budget is needed for: what photos
/// and most plots stay under.
const IMAGE_BYTES_IN_PROPORTION: u64 = 128;

/// What the images of one notebook together may take beyond that: enough for
/// hundreds of sparse plots, which compress better than anything else.
pub(crate) const IMAGE_BUDGET: u64 = 512 * 1024 * 1024;

/// What the terminals of one notebook's text outputs may hold, in bytes. A row
/// takes 6 KB however short its text is, and a full output of 32 rows 197 KB:
/// this is room for 680 full outputs, or for 21,000 of one line.
const TERMINAL_BUDGET: usize = 128 * 1024 * 1024;

/// Why something from a file is not shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Refusal {
    /// It is over a limit by itself, or over what is left for the notebook.
    TooLarge,
    /// It is more than its cell may still draw, and would fit a cell of its own.
    CellFull,
}

/// Why a text is not drawn as Markdown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NotMarkdown {
    /// Its parser panics, or drawing it would use up the stack.
    Unsafe,
    Refused(Refusal),
}

/// What a terminal draws in every frame, as its renderer lays it out.
pub(crate) struct TerminalDrawn {
    pub rows: usize,
    /// Pieces of text that differ in style from the text before them.
    pub runs: usize,
    pub text_length: usize,
    pub rectangles: usize,
}

impl TerminalDrawn {
    fn cost(&self) -> usize {
        [
            COST_OF_OUTPUT,
            self.rows.saturating_mul(COST_OF_TERMINAL_ROW),
            self.runs.saturating_mul(COST_OF_TERMINAL_RUN),
            self.text_length / TERMINAL_BYTES_FOR_ONE_UNIT,
            self.rectangles.saturating_mul(COST_OF_TERMINAL_RECTANGLE),
        ]
        .into_iter()
        .fold(0, usize::saturating_add)
    }
}

/// What may still be built: for a file, what is left of the budgets of the
/// notebook and of the cell being built.
pub(crate) struct OutputLimits {
    is_from_file: bool,
    image_budget: u64,
    terminal_budget: usize,
    drawn_budget: usize,
    /// Lines a terminal keeps above those it draws.
    pub(crate) scrollback: usize,
    /// Whether an output keeps the whole of its text, to be copied and scrolled.
    pub(crate) keeps_text: bool,
}

impl OutputLimits {
    /// For what a kernel sends to an editor.
    pub(crate) fn live() -> Self {
        Self {
            is_from_file: false,
            image_budget: IMAGE_BUDGET,
            terminal_budget: TERMINAL_BUDGET,
            drawn_budget: DRAWN_BUDGET,
            scrollback: alacritty_terminal::term::Config::default().scrolling_history,
            keeps_text: false,
        }
    }

    /// For what a kernel sends to a notebook, and for what the user types into one.
    /// Each line of a terminal takes 3 KB, however short, so a notebook's outputs
    /// keep the text instead, and build the lines above the screen when asked to.
    pub(crate) fn live_in_notebook() -> Self {
        Self {
            scrollback: 0,
            keeps_text: true,
            ..Self::live()
        }
    }

    /// For what a notebook's file holds. One of these measures a whole notebook.
    pub(crate) fn from_file() -> Self {
        Self {
            is_from_file: true,
            ..Self::live_in_notebook()
        }
    }

    pub(crate) fn is_from_file(&self) -> bool {
        self.is_from_file
    }

    /// Gives the cell that is built next a budget of its own.
    pub(crate) fn start_cell(&mut self) {
        self.drawn_budget = DRAWN_BUDGET;
    }

    /// What the cell has left once it draws something that costs `cost`.
    fn drawn_after(&self, cost: usize) -> Result<usize, Refusal> {
        if !self.is_from_file {
            return Ok(self.drawn_budget);
        }
        if cost > DRAWN_BUDGET {
            return Err(Refusal::TooLarge);
        }
        self.drawn_budget.checked_sub(cost).ok_or(Refusal::CellFull)
    }

    /// Whether the cell may still draw something that costs `cost`.
    pub(crate) fn check_drawn(&self, cost: usize) -> Result<(), Refusal> {
        self.drawn_after(cost).map(|_| ())
    }

    /// Charges the cell for something it draws in every frame.
    pub(crate) fn take_drawn(&mut self, cost: usize) -> Result<(), Refusal> {
        self.drawn_budget = self.drawn_after(cost)?;
        Ok(())
    }

    /// Charges for a JSON tree that takes `lines` lines when all of it is open, of
    /// which its first entry takes `first_lines`. Returns how many it may draw: all,
    /// or those the cell has room for.
    pub(crate) fn take_json(
        &mut self,
        lines: usize,
        first_lines: usize,
        text_length: usize,
    ) -> Result<usize, Refusal> {
        if !self.is_from_file {
            return Ok(usize::MAX);
        }
        if text_length > MAX_TEXT_LENGTH {
            return Err(Refusal::TooLarge);
        }
        let first_entry = COST_OF_OUTPUT
            .saturating_add(cost_of_text(text_length))
            .saturating_add(first_lines.saturating_mul(COST_OF_JSON_ENTRY));
        let left = self.drawn_after(first_entry)?;
        let more = lines
            .saturating_sub(first_lines)
            .min(left / COST_OF_JSON_ENTRY);
        self.drawn_budget = left - more * COST_OF_JSON_ENTRY;
        Ok(first_lines.saturating_add(more))
    }

    /// Charges for the backgrounds that a terminal fills, `cells` cells in `runs`
    /// runs of one colour, and returns what they cost. Asked before the terminal
    /// is laid out to be measured, because laying it out takes the time that this
    /// stands for: what is refused here has not taken it.
    pub(crate) fn take_coloured_ground(
        &mut self,
        cells: usize,
        runs: usize,
    ) -> Result<usize, Refusal> {
        let cost = cells
            .saturating_mul(COST_OF_COLOURED_CELL)
            .saturating_add(runs.saturating_mul(runs) / PAIRS_OF_COLOURED_RUNS_FOR_ONE_UNIT);
        self.take_drawn(cost)?;
        Ok(cost)
    }

    /// Charges for a terminal that draws this and holds `held` bytes. `ground` is
    /// what it was already charged for its backgrounds.
    pub(crate) fn take_terminal(
        &mut self,
        drawn: &TerminalDrawn,
        ground: usize,
        held: usize,
    ) -> Result<(), Refusal> {
        if !self.is_from_file {
            return Ok(());
        }
        if drawn.cost().saturating_add(ground) > DRAWN_BUDGET {
            return Err(Refusal::TooLarge);
        }
        let drawn_budget = self.drawn_after(drawn.cost())?;
        let terminal_budget = self
            .terminal_budget
            .checked_sub(held)
            .ok_or(Refusal::TooLarge)?;
        self.drawn_budget = drawn_budget;
        self.terminal_budget = terminal_budget;
        Ok(())
    }

    /// Whether an image with these dimensions may be decoded. `encoded_length` is
    /// what it takes in the file.
    pub(crate) fn take_image(
        &mut self,
        (width, height): (u32, u32),
        encoded_length: usize,
    ) -> bool {
        if !self.is_from_file {
            return true;
        }
        if !fits_in_image((width, height)) {
            return false;
        }
        let decoded = (u64::from(width) * u64::from(height)).saturating_mul(4);
        let in_proportion = (encoded_length as u64).saturating_mul(IMAGE_BYTES_IN_PROPORTION);
        let excess = decoded.saturating_sub(in_proportion);
        let Some(budget) = self.image_budget.checked_sub(excess) else {
            return false;
        };
        self.image_budget = budget;
        true
    }

    /// Whether `text` is drawn as Markdown, and what then happens to the images
    /// written inside it. Charges the cell for what the text draws.
    pub(crate) fn markdown(&mut self, text: &str) -> Result<DataImages, NotMarkdown> {
        if self.is_from_file && text.len() > MAX_TEXT_LENGTH {
            return Err(NotMarkdown::Refused(Refusal::TooLarge));
        }
        let measure = measure_markdown(text).ok_or(NotMarkdown::Unsafe)?;
        if measure.depth > MAX_MARKDOWN_DEPTH {
            return Err(NotMarkdown::Unsafe);
        }
        if !self.is_from_file {
            return Ok(DataImages::Decode);
        }
        self.take_drawn(measure.cost(text.len()))
            .map_err(NotMarkdown::Refused)?;
        Ok(self.data_images(&measure.data_images))
    }

    /// Whether the images written inside a Markdown text are decoded: all of them
    /// or, if one is too large, moves or cannot be measured, none.
    fn data_images(&mut self, addresses: &[CowStr]) -> DataImages {
        if addresses
            .iter()
            .all(|address| self.take_data_image(address))
        {
            DataImages::Decode
        } else {
            DataImages::Off
        }
    }

    /// Reads the address as Markdown's renderer does, and refuses what that would
    /// decode into more than was measured here.
    fn take_data_image(&mut self, address: &str) -> bool {
        let Some((media_type, data)) = address
            .strip_prefix("data:")
            .and_then(|address| address.split_once(','))
        else {
            return false;
        };
        let Some((media_type, "base64")) = media_type.split_once(';') else {
            return false;
        };
        let format = match gpui::ImageFormat::from_mime_type(media_type) {
            Some(gpui::ImageFormat::Png) => ImageFormat::Png,
            Some(gpui::ImageFormat::Jpeg) => ImageFormat::Jpeg,
            Some(gpui::ImageFormat::Webp) => ImageFormat::WebP,
            Some(gpui::ImageFormat::Gif) => ImageFormat::Gif,
            Some(gpui::ImageFormat::Bmp) => ImageFormat::Bmp,
            Some(gpui::ImageFormat::Tiff) => ImageFormat::Tiff,
            Some(gpui::ImageFormat::Ico) => ImageFormat::Ico,
            // Their size is not in a header.
            Some(gpui::ImageFormat::Svg | gpui::ImageFormat::Pnm) | None => return false,
        };
        let Ok(bytes) = BASE64_STANDARD.decode(data) else {
            return false;
        };
        image_dimensions(&bytes, format)
            .is_ok_and(|dimensions| self.take_image(dimensions, data.len()))
            && is_one_picture(&bytes, format)
    }
}

/// Whether a picture of these dimensions is one that is decoded at all.
pub(crate) fn fits_in_image((width, height): (u32, u32)) -> bool {
    let decoded = (u64::from(width) * u64::from(height)).saturating_mul(4);
    width.max(height) <= MAX_IMAGE_SIDE && decoded <= MAX_IMAGE_BYTES
}

/// Reads an image's header, and none of its pixels.
pub(crate) fn image_dimensions(
    bytes: &[u8],
    format: ImageFormat,
) -> image::ImageResult<(u32, u32)> {
    ImageReader::with_format(Cursor::new(bytes), format).into_dimensions()
}

/// Whether an image is a single picture. Markdown's renderer decodes every frame
/// of one that moves, each as large as the whole image, and a few bytes can ask
/// for thousands of them. Asks the decoder itself, for two frames at most.
fn is_one_picture(bytes: &[u8], format: ImageFormat) -> bool {
    match format {
        ImageFormat::Gif => GifDecoder::new(Cursor::new(bytes))
            .is_ok_and(|decoder| decoder.into_frames().take(2).count() < 2),
        ImageFormat::WebP => {
            WebPDecoder::new(Cursor::new(bytes)).is_ok_and(|decoder| !decoder.has_animation())
        }
        _ => true,
    }
}

pub(crate) fn cost_of_text(length: usize) -> usize {
    length / TEXT_BYTES_FOR_ONE_UNIT
}

/// What a data table costs to draw. A table without columns still draws its rows.
pub(crate) fn cost_of_table(rows: usize, columns: usize, text_length: usize) -> usize {
    let cells = rows.saturating_add(1).saturating_mul(columns.max(1));
    COST_OF_OUTPUT
        .saturating_add(cells.saturating_mul(COST_OF_TABLE_CELL))
        .saturating_add(cost_of_text(text_length))
}

/// The end of a text that is too long to show whole, from the start of a line if
/// there is one, and whether anything is left out.
pub(crate) fn end_of_text(text: &str) -> (&str, bool) {
    end_within(text, MAX_TEXT_LENGTH)
}

fn end_within(text: &str, length: usize) -> (&str, bool) {
    if text.len() <= length {
        return (text, false);
    }
    let end = text
        .get(text.ceil_char_boundary(text.len() - length)..)
        .unwrap_or_default();
    let from_a_line = end
        .split_once('\n')
        .map(|(_, lines)| lines)
        .filter(|lines| !lines.is_empty());
    (from_a_line.unwrap_or(end), true)
}

/// Adds `more` to what a stream printed. Says whether its beginning was dropped.
pub(crate) fn append_to_stream(text: &mut String, more: &str) -> bool {
    if text.len().saturating_add(more.len()) <= MAX_STREAM_TEXT_LENGTH {
        text.push_str(more);
        return false;
    }
    // Cut well below the limit, so that what is kept is not moved again for each
    // line that follows.
    let kept_length = MAX_STREAM_TEXT_LENGTH / 4 * 3;
    if more.len() >= kept_length {
        *text = end_within(more, kept_length).0.to_string();
    } else {
        let dropped = text.len() - end_within(text, kept_length - more.len()).0.len();
        text.drain(..dropped);
        text.push_str(more);
    }
    true
}

/// The beginning of a text that is too long to show whole, and whether anything
/// is left out.
pub(crate) fn beginning_of_text(text: &str) -> (&str, bool) {
    if text.len() <= MAX_TEXT_LENGTH {
        return (text, false);
    }
    let beginning = text
        .get(..text.floor_char_boundary(MAX_TEXT_LENGTH))
        .unwrap_or_default();
    (beginning, true)
}

/// What the Markdown parser makes of a text.
#[derive(Default)]
struct MarkdownMeasure<'a> {
    /// Tags inside each other at the deepest place.
    depth: usize,
    blocks: usize,
    code_blocks: usize,
    inline: usize,
    /// The addresses of the images that the text itself holds.
    data_images: Vec<CowStr<'a>>,
}

impl MarkdownMeasure<'_> {
    fn cost(&self, text_length: usize) -> usize {
        COST_OF_OUTPUT
            .saturating_add(self.blocks.saturating_mul(COST_OF_MARKDOWN_BLOCK))
            .saturating_add(self.code_blocks.saturating_mul(COST_OF_MARKDOWN_CODE_BLOCK))
            .saturating_add(self.inline.saturating_mul(COST_OF_MARKDOWN_INLINE))
            .saturating_add(cost_of_text(text_length))
    }
}

/// Reads a text with the parser that draws it, set up as the renderer sets it up,
/// and counts what it reports. Reading Markdown in any other way misses what the
/// parser nests or fills in by rules of its own. Gives `None` if the parser
/// panics, which it does on a few short texts.
fn measure_markdown(text: &str) -> Option<MarkdownMeasure<'_>> {
    catch_unwind(AssertUnwindSafe(|| {
        let mut measure = MarkdownMeasure::default();
        let mut depth: usize = 0;
        for (event, _) in Parser::new_ext(text, PARSE_OPTIONS).into_offset_iter() {
            match event {
                Event::Start(tag) => {
                    depth += 1;
                    measure.depth = measure.depth.max(depth);
                    match tag {
                        Tag::Emphasis
                        | Tag::Strong
                        | Tag::Strikethrough
                        | Tag::Superscript
                        | Tag::Subscript
                        | Tag::Link { .. } => measure.inline += 1,
                        Tag::Image { dest_url, .. } => {
                            measure.blocks += 1;
                            if dest_url.starts_with("data:") {
                                measure.data_images.push(dest_url);
                            }
                        }
                        Tag::CodeBlock(_) => measure.code_blocks += 1,
                        _ => measure.blocks += 1,
                    }
                }
                Event::End(_) => depth = depth.saturating_sub(1),
                Event::Html(_) | Event::DisplayMath(_) | Event::Rule | Event::TaskListMarker(_) => {
                    measure.blocks += 1
                }
                Event::Text(_)
                | Event::Code(_)
                | Event::InlineMath(_)
                | Event::InlineHtml(_)
                | Event::FootnoteReference(_)
                | Event::SoftBreak
                | Event::HardBreak => measure.inline += 1,
            }
        }
        measure
    }))
    .ok()
}

/// Whether HTML is converted: within the time the conversion may take, and
/// without the parser repeating formatting tags over and over. It opens those that
/// were never closed again in every element after them.
pub(crate) fn can_convert_html(html: &str) -> bool {
    if html.len() > MAX_TEXT_LENGTH {
        return false;
    }
    // Of the same tag with the same attributes it repeats three at most.
    const REPEATS_OF_ONE_TAG: usize = 3;
    let mut left_open = HashSet::new();
    let mut tags: usize = 0;
    for (start, _) in html.match_indices('<') {
        tags += 1;
        if tags > MAX_HTML_TAGS {
            return false;
        }
        let Some(tag) = html.get(start + 1..) else {
            continue;
        };
        if let Some(tag) = formatting_tag_left_open(tag) {
            left_open.insert(tag);
        }
    }
    tags.saturating_mul(left_open.len() * REPEATS_OF_ONE_TAG) <= MAX_REPEATED_FORMATTING
}

/// The start tag at the start of `html`, unless it formats nothing or is closed
/// right after its text, as links are. Whatever is not plain to see counts as left
/// open.
fn formatting_tag_left_open(html: &str) -> Option<&str> {
    const FORMATTING_TAGS: [&str; 14] = [
        "a", "b", "big", "code", "em", "font", "i", "nobr", "s", "small", "strike", "strong", "tt",
        "u",
    ];
    let name_length = html
        .bytes()
        .take_while(|byte| byte.is_ascii_alphanumeric())
        .count();
    let (name, attributes) = html.split_at_checked(name_length)?;
    if !FORMATTING_TAGS
        .iter()
        .any(|tag| tag.eq_ignore_ascii_case(name))
    {
        return None;
    }
    let is_closed = skip_attributes(attributes)
        .and_then(|text| text.split_once('<')?.1.strip_prefix('/'))
        .and_then(|end_tag| end_tag.split_at_checked(name_length))
        .is_some_and(|(end_name, rest)| {
            end_name.eq_ignore_ascii_case(name) && rest.starts_with('>')
        });
    let text_follows = html.find(['<', '>']).unwrap_or(html.len());
    (!is_closed).then(|| html.get(..text_follows).unwrap_or(html))
}

/// What follows a tag's attributes and its `>`, if they are written in a way that
/// leaves no doubt where they end.
fn skip_attributes(attributes: &str) -> Option<&str> {
    let mut rest = attributes;
    loop {
        let trimmed = rest.trim_ascii_start();
        if let Some(text) = trimmed.strip_prefix('>') {
            return Some(text);
        }
        if trimmed.len() == rest.len() {
            return None;
        }
        let after_name = trimmed.trim_start_matches(|character: char| {
            character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | ':')
        });
        if after_name.len() == trimmed.len() {
            return None;
        }
        rest = match after_name.strip_prefix('=') {
            None => after_name,
            Some(value) => match value.chars().next()? {
                quote @ ('"' | '\'') => value.get(1..)?.split_once(quote)?.1,
                _ => value.trim_start_matches(|character: char| {
                    !character.is_ascii_whitespace()
                        && !matches!(character, '"' | '\'' | '=' | '<' | '>' | '`')
                }),
            },
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn from_file(markdown: &str) -> Result<DataImages, NotMarkdown> {
        OutputLimits::from_file().markdown(markdown)
    }

    fn from_kernel(markdown: &str) -> Result<DataImages, NotMarkdown> {
        OutputLimits::live().markdown(markdown)
    }

    fn start(text: &str) -> String {
        text.chars().take(30).collect()
    }

    const TOO_LARGE: Result<DataImages, NotMarkdown> = Err(NotMarkdown::Refused(Refusal::TooLarge));

    #[test]
    fn test_ordinary_markdown_is_drawn() {
        let nested_list: String = (0..9)
            .map(|level| format!("{}- level {level}\n", "  ".repeat(level)))
            .collect();
        let wide_table_head = format!("{}|\n{}|\n", "|a".repeat(200), "|-".repeat(200));
        for markdown in [
            "",
            "# Title\n\nText with *emphasis* and `code`.",
            "> quoted\n> > twice\n\n1. one\n   1. two",
            nested_list.as_str(),
            &format!("```\n{}- far to the right\n```", " ".repeat(100)),
            &format!("```\n{}text\n```", " ".repeat(1000)),
            &"| a | b | c |\n".repeat(1000),
            &"-".repeat(10_000),
            &"1986".repeat(1000),
            // Neither nests anything, for all its marks.
            &("[^a]: ".repeat(100) + "x"),
            &("\t".repeat(50) + "- x"),
            // A line with one `|` only ends a table.
            &(wide_table_head.clone() + &"|\n".repeat(200)),
            &(wide_table_head + &"|\r\n".repeat(200)),
        ] {
            assert_eq!(
                from_file(markdown),
                Ok(DataImages::Decode),
                "{}",
                start(markdown)
            );
            assert_eq!(
                from_kernel(markdown),
                Ok(DataImages::Decode),
                "{}",
                start(markdown)
            );
        }
    }

    #[test]
    fn test_nesting_is_what_the_parser_reports() {
        let one_level_a_line = |step: &str, marker: &str| -> String {
            (0..100)
                .map(|level| format!("{}{marker}x\n", step.repeat(level)))
                .collect()
        };
        for markdown in [
            ">".repeat(100) + " x",
            "> ".repeat(100) + "x",
            "- ".repeat(100) + "x",
            "* ".repeat(50) + &"+ ".repeat(50),
            "1. ".repeat(100) + "x",
            "123456789) ".repeat(100),
            "> - 1. ".repeat(34),
            "text\n\n".to_string() + &">".repeat(100),
            one_level_a_line("  ", "- "),
            one_level_a_line("   ", "1. "),
            one_level_a_line("> ", "> "),
            "text\r".to_string() + &">".repeat(100),
            // Every line is inside the footnote of the line before it, though each
            // looks like a list of one item.
            "- [^a]:\n".repeat(30),
            "1. [^a]: \n".repeat(30),
            "> [^a]: \n".repeat(40),
            // Marks inside a line nest as well, and each is drawn with all the
            // styles around it.
            "*a _b ".repeat(40) + "x" + &" b_ a*".repeat(40),
        ] {
            assert_eq!(
                from_file(&markdown),
                Err(NotMarkdown::Unsafe),
                "{}",
                start(&markdown)
            );
            assert_eq!(
                from_kernel(&markdown),
                Err(NotMarkdown::Unsafe),
                "{}",
                start(&markdown)
            );
        }
    }

    #[test]
    fn test_the_depth_limit_counts_tags_of_every_kind() {
        for (levels_at_limit, nest) in [
            // A paragraph is inside the innermost quote, and inside the emphasis.
            (
                MAX_MARKDOWN_DEPTH - 1,
                (|levels| ">".repeat(levels) + " x") as fn(usize) -> String,
            ),
            (MAX_MARKDOWN_DEPTH / 2, |levels| "- ".repeat(levels) + "x"),
            (MAX_MARKDOWN_DEPTH / 3, |levels| "- [^a]:\n".repeat(levels)),
            ((MAX_MARKDOWN_DEPTH - 1) / 2, |levels| {
                "*a _b ".repeat(levels) + "x" + &" b_ a*".repeat(levels)
            }),
        ] {
            let at_limit = nest(levels_at_limit);
            let depth = measure_markdown(&at_limit).map(|measure| measure.depth);
            assert!(
                depth.is_some_and(|depth| depth + 3 > MAX_MARKDOWN_DEPTH),
                "{} is {depth:?} deep",
                start(&at_limit)
            );
            assert_eq!(
                from_kernel(&at_limit),
                Ok(DataImages::Decode),
                "{}",
                start(&at_limit)
            );
            let over_limit = nest(levels_at_limit + 1);
            assert_eq!(
                from_kernel(&over_limit),
                Err(NotMarkdown::Unsafe),
                "{}",
                start(&over_limit)
            );
        }
    }

    #[test]
    fn test_a_text_the_parser_panics_on_is_not_markdown() {
        for markdown in [
            "- [a]:b\n      ",
            "- [docs]: https://example.org\n      \n- two",
        ] {
            assert_eq!(
                from_file(markdown),
                Err(NotMarkdown::Unsafe),
                "{markdown:?}"
            );
            assert_eq!(
                from_kernel(markdown),
                Err(NotMarkdown::Unsafe),
                "{markdown:?}"
            );
        }
    }

    #[test]
    fn test_measuring_does_not_recurse() {
        // On the 2 MiB stack of a test thread.
        let levels = 100_000;
        for markdown in [
            ">".repeat(levels) + " x",
            "- ".repeat(levels) + "x",
            "- [^a]:\n".repeat(levels),
            "1. [^a]: \n".repeat(levels),
            "> [^a]: \n".repeat(levels),
            "*a _b ".repeat(levels) + "x" + &" b_ a*".repeat(levels),
        ] {
            let depth = measure_markdown(&markdown).map(|measure| measure.depth);
            assert!(
                depth.is_some_and(|depth| depth >= levels),
                "{} is {depth:?} deep",
                start(&markdown)
            );
            assert_eq!(from_kernel(&markdown), Err(NotMarkdown::Unsafe));
        }
    }

    #[test]
    fn test_markdown_from_a_file_is_charged_for_what_it_draws() {
        let table = |columns: usize, rows: String| {
            format!(
                "{}|\n{}|\n{rows}",
                "|a".repeat(columns),
                "|-".repeat(columns)
            )
        };
        for markdown in [
            // The parser fills a row up to the width of the head: a line that
            // looks blank is 100 cells.
            table(100, "\u{a0}\n".repeat(1000)),
            table(100, "|x\n".repeat(30)),
            "- item\n".repeat(3000),
            "a line with | in it\n\n".repeat(20_000),
            "---\n\n".repeat(3000),
            // A block of code and a check box take more than a line of text does.
            "```\ncode\n```\n\n".repeat(1300),
            "- [ ] item\n".repeat(1300),
            "x".repeat(MAX_TEXT_LENGTH + 1),
        ] {
            assert_eq!(from_file(&markdown), TOO_LARGE, "{}", start(&markdown));
            assert_eq!(
                from_kernel(&markdown),
                Ok(DataImages::Decode),
                "{}",
                start(&markdown)
            );
        }

        for markdown in [
            table(20, format!("{}|\n", "|0.123456".repeat(20)).repeat(100)),
            "- item\n".repeat(2000),
            "```\ncode\n```\n\n".repeat(1200),
            "- [ ] item\n".repeat(1200),
            "A paragraph of a few words.\n\n".repeat(2000),
            "word ".repeat(100_000),
            "*styled* ".repeat(10_000),
            "x".repeat(MAX_TEXT_LENGTH),
        ] {
            assert_eq!(
                from_file(&markdown),
                Ok(DataImages::Decode),
                "{}",
                start(&markdown)
            );
        }
    }

    #[test]
    fn test_a_cell_draws_within_one_budget() {
        let mut limits = OutputLimits::from_file();
        let list = "- item\n".repeat(1000);
        let drawn = (0..10)
            .take_while(|_| limits.markdown(&list).is_ok())
            .count();
        assert_eq!(drawn, 2, "of lists that would each fit a cell of their own");
        assert_eq!(
            limits.markdown(&list),
            Err(NotMarkdown::Refused(Refusal::CellFull))
        );
        assert_eq!(limits.take_drawn(DRAWN_BUDGET + 1), Err(Refusal::TooLarge));

        limits.start_cell();
        assert!(limits.markdown(&list).is_ok(), "the next cell starts anew");

        limits.start_cell();
        assert_eq!(limits.take_drawn(DRAWN_BUDGET), Ok(()));
        assert_eq!(limits.take_drawn(1), Err(Refusal::CellFull));

        let mut limits = OutputLimits::live();
        let screens = TerminalDrawn {
            rows: usize::MAX,
            runs: usize::MAX,
            text_length: usize::MAX,
            rectangles: usize::MAX,
        };
        assert_eq!(limits.take_drawn(usize::MAX), Ok(()));
        assert!(limits.take_coloured_ground(usize::MAX, usize::MAX).is_ok());
        assert_eq!(limits.take_terminal(&screens, 0, usize::MAX), Ok(()));
        assert_eq!(limits.take_json(usize::MAX, 1, usize::MAX), Ok(usize::MAX));
        assert_eq!(
            OutputLimits::from_file().take_terminal(&screens, 0, 0),
            Err(Refusal::TooLarge)
        );
    }

    #[test]
    fn test_a_terminal_is_charged_for_what_a_frame_paints_of_it() {
        let terminals_in_a_cell = |drawn: TerminalDrawn| {
            let mut limits = OutputLimits::from_file();
            (0..DRAWN_BUDGET)
                .take_while(|_| limits.take_terminal(&drawn, 0, 0).is_ok())
                .count()
        };
        let plain = || TerminalDrawn {
            rows: 32,
            runs: 32,
            text_length: 32 * 40,
            rectangles: 0,
        };
        assert_eq!(terminals_in_a_cell(plain()), 131);
        // Each of these is charged by itself.
        for (drawn, terminals) in [
            (
                TerminalDrawn {
                    rows: 1,
                    runs: 1,
                    text_length: 8,
                    ..plain()
                },
                2526,
            ),
            (
                TerminalDrawn {
                    runs: 32 * 128,
                    ..plain()
                },
                10,
            ),
            (
                TerminalDrawn {
                    text_length: 256 * 1024,
                    ..plain()
                },
                1,
            ),
            (
                TerminalDrawn {
                    rectangles: 32 * 128,
                    ..plain()
                },
                10,
            ),
        ] {
            assert_eq!(terminals_in_a_cell(drawn), terminals);
        }

        // Backgrounds: a screen in one colour for each row, one of as many colours
        // as cells, and the most runs that a cell has room for.
        let grounds_in_a_cell = |cells: usize, runs: usize| {
            let mut limits = OutputLimits::from_file();
            (0..DRAWN_BUDGET)
                .take_while(|_| limits.take_coloured_ground(cells, runs).is_ok())
                .count()
        };
        assert_eq!(grounds_in_a_cell(32 * 128, 32), 3);
        assert_eq!(grounds_in_a_cell(32 * 128, 32 * 128), 0);
        assert_eq!(grounds_in_a_cell(2812, 2812), 1);
        assert_eq!(grounds_in_a_cell(2813, 2813), 0);
        assert_eq!(grounds_in_a_cell(100, 10), 160);

        // A terminal that is too much with its backgrounds is too large, and not
        // merely more than its cell has left.
        let mut limits = OutputLimits::from_file();
        let ground = limits.take_coloured_ground(2700, 2700);
        assert_eq!(ground, Ok(2700 * COST_OF_COLOURED_CELL + 2700 * 2700 / 200));
        assert_eq!(
            limits.take_terminal(
                &TerminalDrawn {
                    rectangles: 3200,
                    ..plain()
                },
                44_550,
                0
            ),
            Err(Refusal::TooLarge)
        );
        assert_eq!(limits.take_terminal(&plain(), 44_550, 0), Ok(()));
        assert_eq!(
            OutputLimits::from_file().take_coloured_ground(usize::MAX, usize::MAX),
            Err(Refusal::TooLarge)
        );
    }

    #[test]
    fn test_a_json_tree_draws_what_the_cell_has_room_for() {
        let mut limits = OutputLimits::from_file();
        assert_eq!(limits.take_json(100, 8, 1000), Ok(100));
        let left = limits.drawn_budget;
        assert_eq!(
            DRAWN_BUDGET - left,
            COST_OF_OUTPUT + 100 * COST_OF_JSON_ENTRY + cost_of_text(1000)
        );

        // More lines than a cell draws: the tree gets what is left.
        let room = (left - COST_OF_OUTPUT) / COST_OF_JSON_ENTRY;
        assert_eq!(limits.take_json(1_000_000, 8, 0), Ok(room));
        assert!(limits.drawn_budget < COST_OF_JSON_ENTRY);
        assert_eq!(limits.take_json(1, 1, 0), Err(Refusal::CellFull));

        assert_eq!(
            OutputLimits::from_file().take_json(1_000_000, 8, 0),
            Ok(3427),
            "the lines that one cell draws of a tree"
        );

        // Its first entry is drawn whole or not at all.
        limits.start_cell();
        assert_eq!(limits.take_drawn(DRAWN_BUDGET - 100), Ok(()));
        assert_eq!(limits.take_json(9, 8, 0), Err(Refusal::CellFull));
        assert_eq!(limits.take_json(9, 1, 0), Ok(6));

        limits.start_cell();
        assert_eq!(limits.take_json(1, 1, MAX_TEXT_LENGTH), Ok(1));
        limits.start_cell();
        assert_eq!(
            limits.take_json(1, 1, MAX_TEXT_LENGTH + 1),
            Err(Refusal::TooLarge)
        );
    }

    #[test]
    fn test_a_data_table_is_charged_for_rows_columns_and_text() {
        let room = (DRAWN_BUDGET - COST_OF_OUTPUT) / COST_OF_TABLE_CELL;
        for (rows, columns, fits) in [
            (100, 20, true),
            (room - 1, 1, true),
            (room, 1, false),
            (0, room, true),
            (0, room + 1, false),
            // A table without columns draws a row for each of its rows.
            (room - 1, 0, true),
            (room, 0, false),
            (usize::MAX, usize::MAX, false),
        ] {
            let cost = cost_of_table(rows, columns, 0);
            assert_eq!(
                cost <= DRAWN_BUDGET,
                fits,
                "{rows} rows by {columns} columns"
            );
        }
        assert_eq!(
            cost_of_table(9, 10, 4000),
            COST_OF_OUTPUT + 100 * COST_OF_TABLE_CELL + 100
        );
        assert_eq!(cost_of_table(100, 20, 0), 12 + 101 * 20 * 8);
    }

    #[test]
    fn test_long_text_is_cut_between_characters_and_lines() {
        let short = "a short text";
        assert_eq!(end_of_text(short), (short, false));
        assert_eq!(beginning_of_text(short), (short, false));
        let at_limit = "x".repeat(MAX_TEXT_LENGTH);
        assert_eq!(end_of_text(&at_limit), (at_limit.as_str(), false));

        let lines =
            "first line\n".to_string() + &"a line of the log\n".repeat(70_000) + "the result";
        let (end, is_cut) = end_of_text(&lines);
        assert!(is_cut);
        assert!(end.len() <= MAX_TEXT_LENGTH && end.len() > MAX_TEXT_LENGTH - 20);
        assert!(end.starts_with("a line of the log\n") && end.ends_with("\nthe result"));

        // Neither cuts a character in two.
        let one_line = "é".repeat(MAX_TEXT_LENGTH) + "a";
        let (end, is_cut) = end_of_text(&one_line);
        assert!(is_cut && end.len() == MAX_TEXT_LENGTH - 1);
        let (beginning, is_cut) = beginning_of_text(&one_line);
        assert!(is_cut && beginning.len() == MAX_TEXT_LENGTH);
        let one_line = "a".to_string() + &"é".repeat(MAX_TEXT_LENGTH);
        let (beginning, is_cut) = beginning_of_text(&one_line);
        assert!(is_cut && beginning.len() == MAX_TEXT_LENGTH - 1);
    }

    #[test]
    fn test_a_stream_keeps_the_end_of_what_it_printed() {
        let line = "é".repeat(499) + "\n";
        let mut text = "first line\n".to_string();
        let mut printed = text.clone();
        while printed.len() + line.len() <= MAX_STREAM_TEXT_LENGTH {
            assert!(!append_to_stream(&mut text, &line));
            printed.push_str(&line);
        }
        let filled = "x".repeat(MAX_STREAM_TEXT_LENGTH - printed.len());
        assert!(!append_to_stream(&mut text, &filled));
        printed.push_str(&filled);
        assert!(text == printed, "text within the limit is changed");
        assert_eq!(text.len(), MAX_STREAM_TEXT_LENGTH);

        assert!(append_to_stream(&mut text, "\nthe result"));
        printed.push_str("\nthe result");
        assert!(text.len() <= MAX_STREAM_TEXT_LENGTH, "{}", text.len());
        assert!(text.len() > MAX_STREAM_TEXT_LENGTH / 2, "{}", text.len());
        assert!(
            printed.ends_with(&text),
            "something else than the end is kept"
        );
        assert!(text.starts_with('é') && text.ends_with("\nthe result"));
        // Room is left, so that the text is not moved for each line that follows.
        assert!(!append_to_stream(&mut text, &line));
    }

    #[test]
    fn test_a_stream_of_one_long_line_is_cut_between_characters() {
        // Characters of two bytes, on both sides of an odd number of bytes.
        for first in ["", "a"] {
            let mut text = first.to_string();
            let long = "é".repeat(MAX_STREAM_TEXT_LENGTH);
            assert!(append_to_stream(&mut text, &long));
            assert!(text.len() <= MAX_STREAM_TEXT_LENGTH, "{}", text.len());
            assert!(text.len() > MAX_STREAM_TEXT_LENGTH / 2, "{}", text.len());
            assert!(long.ends_with(&text));

            let mut text = first.to_string() + &"é".repeat(MAX_STREAM_TEXT_LENGTH / 2);
            assert!(append_to_stream(&mut text, "ü".repeat(64).as_str()));
            assert!(text.len() <= MAX_STREAM_TEXT_LENGTH, "{}", text.len());
            assert!(text.len() > MAX_STREAM_TEXT_LENGTH / 2, "{}", text.len());
            assert!(text.starts_with('é') && text.ends_with(&"ü".repeat(64)));
        }
    }

    #[test]
    fn test_images_are_measured_together() {
        let mut limits = OutputLimits::from_file();
        assert!(limits.take_image((7680, 4320), 1000), "one 8K screen");
        assert!(!limits.take_image((20_000, 20_000), 389_000));
        assert!(!limits.take_image((MAX_IMAGE_SIDE + 1, 1), 100));
        assert!(!limits.take_image((u32::MAX, u32::MAX), usize::MAX));

        let mut limits = OutputLimits::from_file();
        let taken = (0..1000)
            .take_while(|_| limits.take_image((4096, 4096), 100))
            .count();
        assert!((1..=8).contains(&taken), "{taken} images of 64 MB");

        let mut limits = OutputLimits::from_file();
        assert!(
            (0..1000).all(|_| limits.take_image((3000, 2000), 200_000)),
            "photos use up no budget"
        );
    }

    #[test]
    fn test_each_limit_on_an_image_refuses_by_itself() {
        // In proportion to its file, so that no budget is used.
        let in_proportion = usize::MAX;
        let mut limits = OutputLimits::from_file();
        assert!(limits.take_image((16_384, 1), in_proportion));
        assert!(!limits.take_image((16_385, 1), in_proportion));
        assert!(!limits.take_image((1, 16_385), in_proportion));

        // 128 MiB of pixels, at four bytes each.
        assert!(limits.take_image((16_384, 2048), in_proportion));
        assert!(!limits.take_image((16_384, 2049), in_proportion));
        assert_eq!(limits.image_budget, 512 * 1024 * 1024);

        // 64 MiB each from a file of nothing: the budget is what stops them.
        let taken = (0..1000)
            .take_while(|_| limits.take_image((4096, 4096), 0))
            .count();
        assert_eq!(taken, 8);

        // One byte of the file stands for 128 decoded ones.
        let mut limits = OutputLimits::from_file();
        let in_proportion = 4096 * 4096 * 4 / 128;
        assert!(limits.take_image((4096, 4096), in_proportion));
        assert_eq!(limits.image_budget, 512 * 1024 * 1024);
        assert!(limits.take_image((4096, 4096), in_proportion - 1));
        assert_eq!(limits.image_budget, 512 * 1024 * 1024 - 128);

        let mut limits = OutputLimits::live();
        assert!(
            limits.take_image((u32::MAX, u32::MAX), 0),
            "a kernel's image is not measured"
        );
    }

    fn png(width: u32, height: u32) -> String {
        // The header alone; the pixels are never read.
        let mut bytes = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
        bytes.extend(width.to_be_bytes());
        bytes.extend(height.to_be_bytes());
        bytes.extend([1, 0, 0, 0, 0]);
        let checksum = bytes.iter().skip(12).fold(u32::MAX, |checksum, byte| {
            (0..8).fold(checksum ^ u32::from(*byte), |checksum, _| {
                (checksum >> 1) ^ (0xEDB8_8320 & (checksum & 1).wrapping_neg())
            })
        });
        bytes.extend((!checksum).to_be_bytes());
        bytes.extend(b"\0\0\0\0IDAT\x35\xaf\x06\x1e");
        BASE64_STANDARD.encode(bytes)
    }

    fn gif(side: u32, frames: usize) -> String {
        let mut bytes = Vec::new();
        {
            let mut encoder = image::codecs::gif::GifEncoder::new(&mut bytes);
            for _ in 0..frames {
                let frame = image::Frame::new(image::RgbaImage::new(side, side));
                encoder.encode_frame(frame).expect("a frame is encoded");
            }
        }
        BASE64_STANDARD.encode(bytes)
    }

    fn webp(is_animated: bool) -> String {
        let chunk = |name: &[u8; 4], data: &[u8]| {
            let mut chunk = name.to_vec();
            chunk.extend((data.len() as u32).to_le_bytes());
            chunk.extend(data);
            chunk.extend(vec![0; data.len() % 2]);
            chunk
        };
        // One pixel, in the lossless format: its signature and a header of 32 bits.
        let picture = chunk(b"VP8L", &[0x2f, 0, 0, 0, 0]);
        let chunks = if is_animated {
            let mut frame = vec![0; 16];
            frame.extend(&picture);
            [
                // The flag for an animation, and a canvas of one pixel.
                chunk(b"VP8X", &[0x02, 0, 0, 0, 0, 0, 0, 0, 0, 0]),
                chunk(b"ANIM", &[0; 6]),
                chunk(b"ANMF", &frame),
                chunk(b"ANMF", &frame),
            ]
            .concat()
        } else {
            picture
        };
        let mut bytes = b"RIFF".to_vec();
        bytes.extend((chunks.len() as u32 + 4).to_le_bytes());
        bytes.extend(b"WEBP");
        bytes.extend(chunks);
        BASE64_STANDARD.encode(bytes)
    }

    #[test]
    fn test_images_inside_markdown_are_measured() {
        let image = |data: &str| format!("text ![plot](data:image/png;base64,{data}) more");
        let small = image(&png(100, 100));
        let large = image(&png(20_000, 20_000));
        for (markdown, expected) in [
            (
                "no image, but LaTeX: $a\\,b\\;c$".to_string(),
                DataImages::Decode,
            ),
            ("![](attachment:a.png)".to_string(), DataImages::Decode),
            (small.clone(), DataImages::Decode),
            (large.clone(), DataImages::Off),
            (format!("{small}\n{large}"), DataImages::Off),
            (image("bm90IGFuIGltYWdl"), DataImages::Off),
            // The parser resolves these before the renderer looks at the address.
            (large.replace("png;", "png&#59;"), DataImages::Off),
            (large.replace("data:", "d&#97;ta:"), DataImages::Off),
            (large.replace("data:", "data\\:"), DataImages::Off),
            (large.replace("base64,", "base64&comma;"), DataImages::Off),
            (small.replace("png;", "png&#59;"), DataImages::Decode),
            // Not measured, because its size is in no header.
            (small.replace("image/png", "image/svg+xml"), DataImages::Off),
            (small.replace(";base64", ""), DataImages::Off),
        ] {
            assert_eq!(from_file(&markdown), Ok(expected), "{}", start(&markdown));
            assert_eq!(from_kernel(&markdown), Ok(DataImages::Decode));
        }
    }

    #[test]
    fn test_an_image_that_moves_is_not_decoded() {
        let image = |format: &str, data: &str| format!("![a](data:image/{format};base64,{data})");
        for (markdown, expected) in [
            (image("gif", &gif(16, 1)), DataImages::Decode),
            // Every frame is decoded to the size of the whole image.
            (image("gif", &gif(16, 2)), DataImages::Off),
            (image("gif", &gif(16, 50)), DataImages::Off),
            (image("webp", &webp(false)), DataImages::Decode),
            (image("webp", &webp(true)), DataImages::Off),
            // Read as what the address says it is, as the renderer reads it.
            (image("png", &gif(16, 2)), DataImages::Off),
            (image("gif", &png(16, 16)), DataImages::Off),
        ] {
            assert_eq!(from_file(&markdown), Ok(expected), "{}", start(&markdown));
        }

        let mut limits = OutputLimits::from_file();
        assert_eq!(
            limits.markdown(&image("gif", &gif(2000, 2))),
            Ok(DataImages::Off)
        );
    }

    #[test]
    fn test_html_that_repeats_formatting_is_refused() {
        let links: String = (0..500)
            .map(|index| format!("<tr><td><a href=\"/{index}?a>b\">{index}</a></td></tr>"))
            .collect();
        let colors = "<p><font color=\"red\"><b>x</b></font></p>".repeat(900);
        for html in ["<b>4</b>", &links, &colors] {
            assert!(can_convert_html(html));
        }

        let paragraphs = "<p>x".repeat(2000);
        for tag in [
            |index: usize| format!("<b a={index}>"),
            |index: usize| format!("<B\ta={index}>"),
            |index: usize| format!("<i/a={index}>"),
            // Each is closed only for someone who does not read the quotes.
            |index: usize| format!("<a a={index} x=\"></a>\" y>"),
            |index: usize| format!("<a a={index} x='\"' y=\"></a>\">"),
            |index: usize| format!("<a a={index} x=a\" y=\"></a>\">"),
            |index: usize| format!("<b a={index}>x</i>"),
            |index: usize| format!("<b a={index}><td></b>"),
        ] {
            let html: String = (0..500).map(tag).collect();
            assert!(!can_convert_html(&(html + &paragraphs)), "{}", tag(0));
        }

        // Tags without attributes add up as well, if there are enough names.
        let names = "<b><i><u><s><a><tt><em><big><font><code><small><strong><strike>";
        assert!(!can_convert_html(&(names.repeat(3) + &"<p>x".repeat(6000))));
        assert!(can_convert_html(
            &(names.to_string() + &"<p>x".repeat(5000))
        ));
    }

    #[test]
    fn test_html_is_limited_by_its_tags_and_not_by_its_length() {
        let paragraph = |length: usize| format!("<p>{}</p>", "x".repeat(length - 7));
        assert!(can_convert_html(&paragraph(MAX_TEXT_LENGTH)));
        assert!(!can_convert_html(&paragraph(MAX_TEXT_LENGTH + 1)));

        assert!(can_convert_html(&"<br>".repeat(8_192)));
        assert!(!can_convert_html(&"<br>".repeat(8_193)));
        // What takes the time: each element inside the one before it.
        assert!(can_convert_html(&"<ul><li>".repeat(4_096)));
        assert!(!can_convert_html(&"<ul><li>".repeat(4_097)));
    }
}
