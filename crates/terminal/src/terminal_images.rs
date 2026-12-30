//! Images a program prints into the terminal: Sixel, iTerm2's inline files and
//! the Kitty graphics protocol.
//!
//! The terminal's parser drops all three, so [`ImageOutputFilter`] cuts them
//! out of the output before it is parsed and leaves a one-character anchor in
//! their place. The terminal puts that character at its cursor like any other,
//! which is how the place of an image survives whatever else the output does,
//! a synchronized update included. Once parsed, the anchor is replaced by a
//! block of cells that each say which part of which image they show. From
//! then on an image is ordinary cells: it scrolls, is cleared and is
//! overwritten like text.
//!
//! The block is put in once the whole chunk of output is parsed, so text a
//! program writes into the block within that same chunk is covered by the
//! image.

mod image_decoding;
mod iterm_multipart;
mod kitty;
mod sequence_filter;
mod sixel;
mod webp_bounds;
mod webp_lossless;

use crate::keyboard_protocol::KeyboardPushGuard;
use std::collections::VecDeque;
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use alacritty_terminal::Term;
use alacritty_terminal::event_loop::OutputFilter;
use alacritty_terminal::grid::Dimensions as _;
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::cell::{Cell, Flags};
use alacritty_terminal::vte::ansi::{Color, Rgb};
use collections::{BTreeMap, HashMap};
use gpui::RenderImage;
use parking_lot::Mutex;

pub use image_decoding::CellMetrics;
use image_decoding::{
    DecodedImage, Dimension, ImageExtent, ItermFile, decode_iterm_data, decode_iterm_file,
    image_extent,
};
use iterm_multipart::ItermMultipart;
use kitty::{KittyAction, KittyChunks, KittyCommand};
use sequence_filter::{ImageSequence, SequenceFilter};

/// How much decoded image data one terminal keeps. Past it the oldest image
/// goes first.
pub const MAX_DECODED_BYTES: usize = 32 * 1024 * 1024;
/// A terminal keeps no more images than this, however small they are.
const MAX_IMAGES: usize = 1024;
const MAX_PLACEMENTS_PER_IMAGE: usize = 256;
const MAX_PLACEMENT: u32 = 0xff_ffff;
const POSITION_BITS: u32 = 12;
const POSITION_MASK: u32 = (1 << POSITION_BITS) - 1;

/// Anchors are private-use characters from here to the end of plane 16.
const ANCHOR_BASE: u32 = 0x10_e000;
const ANCHOR_COUNT: u32 = 0x1ffe;
/// How far above the cursor an anchor is looked for. It is where the cursor
/// was left, or a line above, unless the same chunk of output went on to
/// scroll it away; one that this much followed is given up on, so that an
/// anchor that was overwritten costs a look at these lines and not at all of
/// the scrollback.
const ANCHOR_SEARCH_LINES: i32 = 4096;
/// How many lines the images of one chunk of output may scroll the terminal
/// by. The anchors of any more would be out of reach of the search above,
/// and a few bytes ask for a thousand lines.
const MAX_LINE_FEEDS_PER_CHUNK: u32 = ANCHOR_SEARCH_LINES as u32;
/// How many cells the images of one chunk of output may be given, each counted
/// as far as it fits on the screen. A few bytes ask for a screenful, and they
/// are filled with the terminal locked.
const MAX_CELLS_PER_CHUNK: u64 = 1 << 20;
const BACKSPACE: u8 = 0x08;

/// How long images may be decoded for in any stretch of `DECODE_WINDOW`. That
/// is done on the thread that draws the window, or on the one that also writes
/// what is typed into the terminal.
const DECODE_TIME_PER_WINDOW: Duration = Duration::from_millis(250);
const DECODE_WINDOW: Duration = Duration::from_secs(1);

/// Two kinds of underline at once. The parser clears every kind before it
/// sets one, so no output can make a cell carry two, and a cell that does was
/// written here.
const IMAGE_CELL_FLAGS: Flags = Flags::UNDERCURL.union(Flags::DOTTED_UNDERLINE);

/// The part of an image a cell shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImageCell {
    pub placement: u32,
    pub column: u32,
    pub row: u32,
}

impl ImageCell {
    pub fn of(cell: &Cell) -> Option<Self> {
        if !cell.flags.contains(IMAGE_CELL_FLAGS) {
            return None;
        }
        let (Color::Spec(placement), Color::Spec(position)) = (cell.fg, cell.bg) else {
            return None;
        };
        let position = number_of(position);
        Some(Self {
            placement: number_of(placement),
            column: position & POSITION_MASK,
            row: position >> POSITION_BITS,
        })
    }

    pub(crate) fn to_cell(self) -> Cell {
        Cell {
            fg: Color::Spec(color_of(self.placement)),
            bg: Color::Spec(color_of(self.row << POSITION_BITS | self.column)),
            flags: IMAGE_CELL_FLAGS,
            ..Cell::default()
        }
    }
}

/// A rectangle of cells that shows one piece of one image.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImageSlice {
    pub placement: u32,
    /// The screen row and column of its top left cell.
    pub line: i32,
    pub column: usize,
    pub columns: usize,
    pub rows: usize,
    /// The cell of the image that its top left cell shows.
    pub image_column: u32,
    pub image_row: u32,
}

/// Gathers the image cells of a screen into as few rectangles as cover them,
/// so that an image is drawn once and not once a cell. `cells` come a row at
/// a time and left to right, each with its screen row and column.
pub fn image_slices<'a>(cells: impl Iterator<Item = (i32, usize, &'a Cell)>) -> Vec<ImageSlice> {
    let mut slices: Vec<ImageSlice> = Vec::new();
    // Where the run that started at this column, showing this part of this
    // image, went. A run right below it that carries on from it joins it.
    let mut above: HashMap<(u32, usize, u32), usize> = HashMap::default();
    let mut close = |run: ImageSlice, slices: &mut Vec<ImageSlice>| {
        let key = (run.placement, run.column, run.image_column);
        if let Some(slice) = above.get(&key).and_then(|index| slices.get_mut(*index))
            && slice.columns == run.columns
            && slice.line + slice.rows as i32 == run.line
            && slice.image_row + slice.rows as u32 == run.image_row
        {
            slice.rows += 1;
            return;
        }
        above.insert(key, slices.len());
        slices.push(run);
    };

    let mut run: Option<ImageSlice> = None;
    for (line, column, cell) in cells {
        let image = ImageCell::of(cell);
        if let (Some(run), Some(image)) = (run.as_mut(), image)
            && run.placement == image.placement
            && run.line == line
            && run.column + run.columns == column
            && run.image_row == image.row
            && run.image_column + run.columns as u32 == image.column
        {
            run.columns += 1;
            continue;
        }
        if let Some(finished) = run.take() {
            close(finished, &mut slices);
        }
        run = image.map(|image| ImageSlice {
            placement: image.placement,
            line,
            column,
            columns: 1,
            rows: 1,
            image_column: image.column,
            image_row: image.row,
        });
    }
    if let Some(finished) = run {
        close(finished, &mut slices);
    }
    slices
}

fn number_of(color: Rgb) -> u32 {
    u32::from(color.r) << 16 | u32::from(color.g) << 8 | u32::from(color.b)
}

fn color_of(number: u32) -> Rgb {
    Rgb {
        r: (number >> 16) as u8,
        g: (number >> 8) as u8,
        b: number as u8,
    }
}

/// An image where it was put, and the size it is drawn at there. The size is
/// in cells, so the image keeps to its cells when the font size changes.
#[derive(Clone)]
pub struct PlacedImage {
    pub image: Arc<RenderImage>,
    pub columns: f32,
    pub rows: f32,
}

struct StoredImage {
    image: Arc<RenderImage>,
    width: u32,
    height: u32,
    bytes: usize,
    kitty_id: Option<u32>,
    placements: Vec<u32>,
    /// Whether a window may hold a copy of it.
    drawn: bool,
}

struct Placement {
    image: u32,
    columns: f32,
    rows: f32,
}

#[derive(Default)]
struct ImagesState {
    metrics: CellMetrics,
    /// By the order they arrived in, which is the order they are dropped in.
    images: BTreeMap<u32, StoredImage>,
    placements: HashMap<u32, Placement>,
    kitty_images: HashMap<u32, u32>,
    next_image: u32,
    next_placement: u32,
    decoded_bytes: usize,
    dropped: Vec<Arc<RenderImage>>,
}

impl ImagesState {
    fn remove_image(&mut self, image: u32) {
        let Some(stored) = self.images.remove(&image) else {
            return;
        };
        for placement in &stored.placements {
            self.placements.remove(placement);
        }
        if let Some(kitty_id) = stored.kitty_id
            && self.kitty_images.get(&kitty_id) == Some(&image)
        {
            self.kitty_images.remove(&kitty_id);
        }
        self.decoded_bytes -= stored.bytes;
        // Only a window that drew it has something to release. The rest are
        // let go of here: nobody may be drawing this terminal, and then
        // nobody comes for them.
        if stored.drawn {
            self.dropped.push(stored.image);
        }
    }

    fn remove_placement(&mut self, placement: u32) {
        let Some(removed) = self.placements.remove(&placement) else {
            return;
        };
        let Some(stored) = self.images.get_mut(&removed.image) else {
            return;
        };
        stored.placements.retain(|other| *other != placement);
        // The program has no name to show it by again.
        if stored.kitty_id.is_none() && stored.placements.is_empty() {
            self.remove_image(removed.image);
        }
    }
}

/// The images of one terminal, shared by whoever reads its output and whoever
/// draws it.
pub struct TerminalImages {
    enabled: AtomicBool,
    state: Mutex<ImagesState>,
}

impl TerminalImages {
    pub fn new(enabled: bool) -> Arc<Self> {
        Arc::new(Self {
            enabled: AtomicBool::new(enabled),
            state: Mutex::default(),
        })
    }

    pub fn set_enabled(&self, enabled: bool) {
        self.enabled.store(enabled, Ordering::Relaxed);
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::Relaxed)
    }

    pub fn set_metrics(&self, metrics: CellMetrics) {
        self.state.lock().metrics = metrics;
    }

    fn metrics(&self) -> CellMetrics {
        self.state.lock().metrics
    }

    fn has_placement(&self, placement: u32) -> bool {
        self.state.lock().placements.contains_key(&placement)
    }

    /// Looks a placement up without counting its image as drawn.
    #[cfg(test)]
    pub fn placement(&self, placement: u32) -> Option<PlacedImage> {
        let state = self.state.lock();
        let placed = state.placements.get(&placement)?;
        Some(PlacedImage {
            image: state.images.get(&placed.image)?.image.clone(),
            columns: placed.columns,
            rows: placed.rows,
        })
    }

    /// The image of a placement, for whoever is about to draw it: from here
    /// on a window is taken to hold the image, and it is handed to
    /// [`Self::take_dropped`] once nothing shows it.
    pub fn placement_to_draw(&self, placement: u32) -> Option<PlacedImage> {
        let mut state = self.state.lock();
        let placed = state.placements.get(&placement)?;
        let (image, columns, rows) = (placed.image, placed.columns, placed.rows);
        let stored = state.images.get_mut(&image)?;
        stored.drawn = true;
        Some(PlacedImage {
            image: stored.image.clone(),
            columns,
            rows,
        })
    }

    /// Whether no image is shown anywhere, which is the usual case and lets
    /// whoever draws the terminal skip looking for them.
    pub fn is_empty(&self) -> bool {
        self.state.lock().placements.is_empty()
    }

    /// The images that were drawn and that nothing shows any more, for the
    /// caller to release from the windows that drew them.
    pub fn take_dropped(&self) -> Vec<Arc<RenderImage>> {
        std::mem::take(&mut self.state.lock().dropped)
    }

    /// Drops every image, as when the terminal goes away.
    pub fn clear(&self) -> Vec<Arc<RenderImage>> {
        let mut state = self.state.lock();
        let images: Vec<u32> = state.images.keys().copied().collect();
        for image in images {
            state.remove_image(image);
        }
        std::mem::take(&mut state.dropped)
    }

    fn extent(
        &self,
        image_width: u32,
        image_height: u32,
        width: Dimension,
        height: Dimension,
        preserve_aspect_ratio: bool,
    ) -> ImageExtent {
        let metrics = self.metrics();
        image_extent(
            image_width,
            image_height,
            width,
            height,
            preserve_aspect_ratio,
            metrics,
        )
    }

    fn add(&self, image: DecodedImage, kitty_id: Option<u32>) -> Option<u32> {
        let (width, height, bytes) = (image.width, image.height, image.rgba.len());
        let mut pixels = image.rgba;
        // The renderer takes blue first.
        for pixel in pixels.chunks_exact_mut(4) {
            pixel.swap(0, 2);
        }
        let frame = image::Frame::new(image::RgbaImage::from_raw(width, height, pixels)?);

        let mut state = self.state.lock();
        state.next_image = state.next_image.wrapping_add(1);
        let key = state.next_image;
        state.images.insert(
            key,
            StoredImage {
                image: Arc::new(RenderImage::new(vec![frame])),
                width,
                height,
                bytes,
                kitty_id,
                placements: Vec::new(),
                drawn: false,
            },
        );
        state.decoded_bytes += bytes;
        if let Some(kitty_id) = kitty_id
            && let Some(replaced) = state.kitty_images.insert(kitty_id, key)
        {
            state.remove_image(replaced);
        }
        while state.decoded_bytes > MAX_DECODED_BYTES || state.images.len() > MAX_IMAGES {
            let Some(oldest) = state
                .images
                .keys()
                .next()
                .copied()
                .filter(|oldest| *oldest != key)
            else {
                break;
            };
            state.remove_image(oldest);
        }
        Some(key)
    }

    fn place(&self, image: u32, extent: ImageExtent) -> Option<u32> {
        let mut state = self.state.lock();
        if !state.images.contains_key(&image) {
            return None;
        }
        let placement = loop {
            state.next_placement = state.next_placement % MAX_PLACEMENT + 1;
            if !state.placements.contains_key(&state.next_placement) {
                break state.next_placement;
            }
        };
        let (cell_width, cell_height) = state.metrics.cell_size();
        state.placements.insert(
            placement,
            Placement {
                image,
                columns: extent.width / cell_width,
                rows: extent.height / cell_height,
            },
        );
        let stored = state.images.get_mut(&image)?;
        stored.placements.push(placement);
        let outdated = (stored.placements.len() > MAX_PLACEMENTS_PER_IMAGE)
            .then(|| stored.placements.remove(0));
        if let Some(outdated) = outdated {
            state.placements.remove(&outdated);
        }
        Some(placement)
    }

    fn remove_placement(&self, placement: u32) {
        self.state.lock().remove_placement(placement);
    }

    /// Lets go of an image that was kept to be shown and could not be, unless
    /// the program has a name to show it by later.
    fn forget_unplaced(&self, image: u32) {
        let mut state = self.state.lock();
        if state
            .images
            .get(&image)
            .is_some_and(|stored| stored.kitty_id.is_none() && stored.placements.is_empty())
        {
            state.remove_image(image);
        }
    }

    fn kitty_image(&self, kitty_id: u32) -> Option<(u32, u32, u32)> {
        let state = self.state.lock();
        let image = *state.kitty_images.get(&kitty_id)?;
        let stored = state.images.get(&image)?;
        Some((image, stored.width, stored.height))
    }

    /// Takes every image off the screen. With `free`, or for an image the
    /// program cannot name later, its data goes too.
    fn remove_placements(&self, kitty_id: Option<u32>, free: bool) {
        let mut state = self.state.lock();
        let images: Vec<u32> = match kitty_id {
            Some(kitty_id) => state
                .kitty_images
                .get(&kitty_id)
                .copied()
                .into_iter()
                .collect(),
            None => state.images.keys().copied().collect(),
        };
        for image in images {
            let Some(stored) = state.images.get_mut(&image) else {
                continue;
            };
            if free || stored.kitty_id.is_none() {
                state.remove_image(image);
            } else {
                for placement in std::mem::take(&mut stored.placements) {
                    state.placements.remove(&placement);
                }
            }
        }
    }
}

/// Keeps one kind of work a few bytes can ask for much of, decoding first of
/// all, from taking all of a thread's time. Once it has had its share of a
/// window it is dropped until the window is over, and for as many more as it
/// takes to make up for a piece that took longer than that.
struct DecodeBudget {
    window_start: Instant,
    spent: Duration,
}

impl DecodeBudget {
    fn new(now: Instant) -> Self {
        Self {
            window_start: now,
            spent: Duration::ZERO,
        }
    }

    /// Whether an image may be decoded at `now`.
    fn allows(&mut self, now: Instant) -> bool {
        let elapsed = now.saturating_duration_since(self.window_start);
        let windows =
            u32::try_from(elapsed.as_nanos() / DECODE_WINDOW.as_nanos()).unwrap_or(u32::MAX);
        if windows > 0 {
            self.spent = self
                .spent
                .saturating_sub(DECODE_TIME_PER_WINDOW.saturating_mul(windows));
            self.window_start = if self.spent.is_zero() {
                now
            } else {
                self.window_start + DECODE_WINDOW.saturating_mul(windows)
            };
        }
        self.spent < DECODE_TIME_PER_WINDOW
    }

    /// Runs `work` and counts the time it takes, unless the share is used up.
    fn run<D>(&mut self, work: impl FnOnce() -> D) -> Option<D> {
        let started = Instant::now();
        if !self.allows(started) {
            return None;
        }
        let done = work();
        self.spent += started.elapsed();
        Some(done)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CursorAfter {
    Unmoved,
    RightOfLastRow,
    BelowImage,
}

/// Kitty images are not logged: the program is told of those.
fn log_refused(kind: &str, bytes: usize, out_of_time: bool) {
    let reason = if out_of_time {
        "too much time went into decoding images just before"
    } else {
        "it is not an image to show inline, cannot be decoded, or is too large"
    };
    log::debug!("{kind} image of {bytes} bytes is not shown: {reason}");
}

struct PendingAnchor {
    character: char,
    placement: u32,
    columns: u32,
    rows: u32,
    /// Which row of the image the anchor stands in.
    row: u32,
    /// How many bytes had been handed to the parser, the anchor included,
    /// when it was written. It is in the terminal once that many are parsed.
    emitted: u64,
}

struct ImagePlacer {
    images: Arc<TerminalImages>,
    kitty_chunks: KittyChunks,
    iterm_multipart: ItermMultipart,
    /// In the order they were written.
    pending_anchors: VecDeque<PendingAnchor>,
    next_anchor: u32,
    /// How many bytes were handed to the parser before the output being
    /// filtered now, and how long that output was when its filtering began.
    emitted: u64,
    output_start: usize,
    /// How many line feeds were written for images into that output.
    line_feeds: u32,
    /// How many cells the images of that output were given.
    filled_cells: u64,
    /// How much of that output is accounted for, as the program's own or as
    /// written here.
    output_counted: usize,
    /// Set when what the terminal shows changed without a byte for the
    /// parser, which is what a redraw is otherwise asked for.
    changed_without_output: bool,
    decode_budget: DecodeBudget,
    /// Apart from `decode_budget`: a program that takes away an image it has
    /// just shown would otherwise find the time used up by decoding it, and
    /// the image would stay.
    delete_budget: DecodeBudget,
    reply: Box<dyn Fn(Vec<u8>) + Send>,
}

impl ImagePlacer {
    fn on_sequence(&mut self, sequence: ImageSequence<'_>, output: &mut Vec<u8>) {
        if !self.images.is_enabled() {
            return;
        }
        self.count_output(output.len());
        self.apply(sequence, output);
        self.output_counted = output.len();
    }

    /// Counts what the program wrote itself up to `length` of the output.
    fn count_output(&mut self, length: usize) {
        self.iterm_multipart
            .pass_output(length.saturating_sub(self.output_counted));
        self.output_counted = length;
    }

    fn apply(&mut self, sequence: ImageSequence<'_>, output: &mut Vec<u8>) {
        // Anything else between the parts of a file means that whoever sent
        // them is not going to finish it.
        if !matches!(
            sequence,
            ImageSequence::ItermFilePart(_) | ImageSequence::ItermFileEnd
        ) {
            self.iterm_multipart.abandon();
        }
        match sequence {
            ImageSequence::ItermFile(body) => {
                self.show_iterm(body.len(), || decode_iterm_file(body), output);
            }
            ImageSequence::ItermMultipartFile(arguments) => self.iterm_multipart.begin(arguments),
            ImageSequence::ItermFilePart(part) => self.iterm_multipart.append(part),
            ImageSequence::ItermFileEnd => {
                if let Some((arguments, data)) = self.iterm_multipart.finish() {
                    let decode = || decode_iterm_data(arguments, &data);
                    self.show_iterm(data.len(), decode, output);
                }
            }
            ImageSequence::Sixel { data, .. } => {
                let decoded = self.decode(|| sixel::decode_sixel(data));
                let Some(Some(decoded)) = decoded else {
                    log_refused("a sixel", data.len(), decoded.is_none());
                    return;
                };
                let extent = self.images.extent(
                    decoded.width,
                    decoded.height,
                    Dimension::Auto,
                    Dimension::Auto,
                    true,
                );
                if let Some(image) = self.keep(decoded, None) {
                    self.place(image, extent, CursorAfter::BelowImage, output);
                }
            }
            ImageSequence::Kitty(body) => self.on_kitty(body, output),
            ImageSequence::Reset => self.kitty_chunks.abandon(),
        }
    }

    /// Draws the inline file of iTerm2 that `decode` makes of `bytes` bytes.
    fn show_iterm(
        &mut self,
        bytes: usize,
        decode: impl FnOnce() -> Option<ItermFile>,
        output: &mut Vec<u8>,
    ) {
        let decoded = self.decode(decode);
        let Some(Some(file)) = decoded else {
            log_refused("an iTerm2", bytes, decoded.is_none());
            return;
        };
        let extent = self.images.extent(
            file.image.width,
            file.image.height,
            file.width,
            file.height,
            file.preserve_aspect_ratio,
        );
        if let Some(image) = self.keep(file.image, None) {
            self.place(image, extent, CursorAfter::RightOfLastRow, output);
        }
    }

    /// Runs `decode`, unless decoding has had its share of this thread's
    /// time for now.
    fn decode<D>(&mut self, decode: impl FnOnce() -> D) -> Option<D> {
        self.decode_budget.run(decode)
    }

    fn decode_kitty(
        &mut self,
        command: &KittyCommand,
        payload: &[u8],
    ) -> Result<DecodedImage, &'static str> {
        self.decode(|| command.decode(payload))
            .unwrap_or(Err("EBUSY:too many images at once"))
    }

    /// Moves the cursor past the room the image needs and writes the anchor
    /// the image will take the place of. False when it is not to be shown.
    fn place(
        &mut self,
        image: u32,
        extent: ImageExtent,
        cursor_after: CursorAfter,
        output: &mut Vec<u8>,
    ) -> bool {
        // The anchor goes in the image's last row, written once the lines
        // above it have scrolled as far as they will. Written in the first
        // row, it would scroll away with that row where no history is kept,
        // and take the whole of an image taller than the screen with it.
        let last_row = extent.rows.saturating_sub(1);
        let line_feeds = self.line_feeds
            + match cursor_after {
                CursorAfter::Unmoved => 0,
                CursorAfter::RightOfLastRow => last_row,
                CursorAfter::BelowImage => last_row + 1,
            };
        let metrics = self.images.metrics();
        let screen_rows = metrics.rows.max(1);
        // One that leaves the cursor alone made no room below the screen, and
        // output that scrolls it up afterwards is not to give it more rows
        // than were counted. The rows of any other past a screenful are held
        // to `MAX_LINE_FEEDS_PER_CHUNK`.
        let rows = match cursor_after {
            CursorAfter::Unmoved => extent.rows.min(screen_rows),
            CursorAfter::RightOfLastRow | CursorAfter::BelowImage => extent.rows,
        };
        let filled_cells = self.filled_cells
            + u64::from(rows.min(screen_rows))
                * u64::from(extent.columns.min(metrics.columns.max(1)));
        let anchor = (line_feeds <= MAX_LINE_FEEDS_PER_CHUNK
            && filled_cells <= MAX_CELLS_PER_CHUNK
            && self.pending_anchors.len() < ANCHOR_COUNT as usize)
            .then(|| char::from_u32(ANCHOR_BASE + self.next_anchor))
            .flatten();
        let Some(character) = anchor else {
            log::debug!("an image is not shown: too many came in one piece of output");
            self.images.forget_unplaced(image);
            return false;
        };
        let Some(placement) = self.images.place(image, extent) else {
            return false;
        };
        self.next_anchor = (self.next_anchor + 1) % ANCHOR_COUNT;
        self.line_feeds = line_feeds;
        self.filled_cells = filled_cells;

        let row = match cursor_after {
            CursorAfter::Unmoved => 0,
            CursorAfter::BelowImage | CursorAfter::RightOfLastRow => {
                output.extend(std::iter::repeat_n(b'\n', last_row as usize));
                last_row
            }
        };
        let mut utf8 = [0; 4];
        output.extend_from_slice(character.encode_utf8(&mut utf8).as_bytes());
        self.pending_anchors.push_back(PendingAnchor {
            character,
            placement,
            columns: extent.columns,
            rows,
            row,
            emitted: self.emitted + (output.len() - self.output_start) as u64,
        });
        output.push(BACKSPACE);
        match cursor_after {
            CursorAfter::Unmoved => {}
            CursorAfter::BelowImage => output.push(b'\n'),
            CursorAfter::RightOfLastRow => {
                output.extend_from_slice(format!("\x1b[{}C", extent.columns).as_bytes());
            }
        }
        true
    }

    /// Room for an image may be made by letting go of one that is on the
    /// screen, under the same name or as the oldest, which no output tells the
    /// terminal of.
    fn keep(&mut self, image: DecodedImage, kitty_id: Option<u32>) -> Option<u32> {
        self.changed_without_output = true;
        let started = Instant::now();
        let kept = self.images.add(image, kitty_id);
        self.decode_budget.spent += started.elapsed();
        kept
    }

    fn on_kitty(&mut self, body: &[u8], output: &mut Vec<u8>) {
        let Some((mut command, payload)) = self.kitty_chunks.receive(body) else {
            return;
        };
        // A program that numbers its image instead of naming it is told the
        // name to use from then on.
        if command.image_id == 0 && command.image_number != 0 {
            command.image_id = 0x8000_0000 | command.image_number;
        }
        let kitty_id = (command.image_id != 0).then_some(command.image_id);

        let result = match command.action {
            KittyAction::Query => self.decode_kitty(&command, &payload).map(|_| ()),
            KittyAction::Transmit => self.decode_kitty(&command, &payload).and_then(|decoded| {
                self.keep(decoded, kitty_id)
                    .map(|_| ())
                    .ok_or("EINVAL:the image cannot be kept")
            }),
            KittyAction::TransmitAndShow => {
                self.decode_kitty(&command, &payload).and_then(|decoded| {
                    let (width, height) = (decoded.width, decoded.height);
                    let image = self
                        .keep(decoded, kitty_id)
                        .ok_or("EINVAL:the image cannot be kept")?;
                    self.show(&command, image, width, height, output)
                })
            }
            KittyAction::Show => match kitty_id.and_then(|id| self.images.kitty_image(id)) {
                Some((image, width, height)) => self.show(&command, image, width, height, output),
                None => Err("ENOENT:no image has that id"),
            },
            KittyAction::Delete => {
                // Each looks through every image kept, and a few bytes ask for one.
                let images = &self.images;
                let deleted = self.delete_budget.run(|| match command.delete {
                    b'a' | b'A' => images.remove_placements(None, command.delete == b'A'),
                    b'i' | b'I' if kitty_id.is_some() => {
                        images.remove_placements(kitty_id, command.delete == b'I')
                    }
                    _ => {}
                });
                self.changed_without_output |= deleted.is_some();
                return;
            }
            KittyAction::Other => Err("EINVAL:the action is not supported"),
        };
        if let Some(reply) = command.reply(result) {
            (self.reply)(reply);
        }
    }

    fn show(
        &mut self,
        command: &KittyCommand,
        image: u32,
        width: u32,
        height: u32,
        output: &mut Vec<u8>,
    ) -> Result<(), &'static str> {
        // Shown through placeholder characters the program prints itself, which
        // are not understood here. Told so, it can print text instead.
        if command.virtual_placement {
            self.images.forget_unplaced(image);
            return Err("EINVAL:Unicode placeholders are not supported");
        }
        let cells = |count: u32| {
            if count == 0 {
                Dimension::Auto
            } else {
                Dimension::Cells(count)
            }
        };
        let extent = self.images.extent(
            width,
            height,
            cells(command.columns),
            cells(command.rows),
            false,
        );
        let cursor_after = if command.keep_cursor {
            CursorAfter::Unmoved
        } else {
            CursorAfter::RightOfLastRow
        };
        if self.place(image, extent, cursor_after, output) {
            Ok(())
        } else {
            Err("EBUSY:too many images in one piece of output")
        }
    }

    /// Replaces each anchor the terminal has drawn by the cells of its image.
    /// The parser is holding the last `held_back` bytes it was handed back
    /// for a synchronized update.
    fn expand_anchors<T>(&mut self, term: &mut Term<T>, held_back: usize) {
        // An anchor the parser holds back is not in the terminal yet. The
        // ones before it are, or were, and are looked for now: one update
        // may follow another without a moment in which none is held back.
        let parsed = self.emitted.saturating_sub(held_back as u64);
        let due = self
            .pending_anchors
            .partition_point(|anchor| anchor.emitted <= parsed);
        if due == 0 {
            return;
        }
        let mut due: HashMap<char, PendingAnchor> = self
            .pending_anchors
            .drain(..due)
            .map(|anchor| (anchor.character, anchor))
            .collect();

        let scroll_region = term.scroll_region().start.0..term.scroll_region().end.0;
        let grid = term.grid_mut();
        let columns = grid.columns();
        let top = grid.topmost_line().0;
        let bottom = grid.bottommost_line().0;
        let cursor_line = grid.cursor.point.line.0;
        let first_line = top.max(cursor_line.saturating_sub(ANCHOR_SEARCH_LINES));

        let mut found = Vec::new();
        let lines = (first_line..=cursor_line)
            .rev()
            .chain(cursor_line + 1..=bottom);
        'lines: for line in lines {
            for column in 0..columns {
                let character = grid[Line(line)][Column(column)].c;
                if (character as u32) < ANCHOR_BASE {
                    continue;
                }
                if let Some(anchor) = due.remove(&character) {
                    found.push((line, column, anchor));
                    if due.is_empty() {
                        break 'lines;
                    }
                }
            }
        }
        // Overwritten, or scrolled out of reach, before it was seen.
        for lost in due.into_values() {
            self.images.remove_placement(lost.placement);
        }

        // In the order the program sent them, so that of two images that
        // overlap the later one is on top.
        found.sort_unstable_by_key(|(_, _, anchor)| anchor.emitted);
        for (line, column, anchor) in found {
            // Taken away by the output that followed it: there is no image to
            // fill cells with, only the character it left to take out.
            if !self.images.has_placement(anchor.placement) {
                grid[Line(line)][Column(column)] = Cell::default();
                continue;
            }
            let first_line = highest_image_line(line, &scroll_region, top, bottom);
            let last_column = columns.min(column + anchor.columns as usize) - 1;
            for row in 0..anchor.rows {
                let image_line = line - anchor.row as i32 + row as i32;
                if image_line < first_line {
                    continue;
                }
                if image_line > bottom {
                    break;
                }
                let grid_row = &mut grid[Line(image_line)];
                // Half of a wide character left on either side would be
                // drawn over the image.
                if column > 0
                    && grid_row[Column(column)]
                        .flags
                        .contains(Flags::WIDE_CHAR_SPACER)
                {
                    grid_row[Column(column - 1)] = Cell::default();
                }
                if last_column + 1 < columns
                    && grid_row[Column(last_column)]
                        .flags
                        .contains(Flags::WIDE_CHAR)
                {
                    grid_row[Column(last_column + 1)] = Cell::default();
                }
                for image_column in column..=last_column {
                    grid_row[Column(image_column)] = ImageCell {
                        placement: anchor.placement,
                        column: (image_column - column) as u32,
                        row,
                    }
                    .to_cell();
                }
            }
        }
    }
}

/// How far up the image whose anchor is in `line` may be drawn. The line feeds
/// written for it made room only where the terminal scrolls; anything further
/// up is text that is still to be seen there.
fn highest_image_line(line: i32, scroll_region: &Range<i32>, top: i32, bottom: i32) -> i32 {
    if scroll_region.contains(&line) {
        // Lines that leave a region at the top of the screen go on in the
        // scrollback, and past the end of that, or where there is none, are
        // gone. Those that leave any other region are gone at once.
        if scroll_region.start == 0 {
            top
        } else {
            scroll_region.start
        }
    } else if line == bottom {
        // Nothing scrolls below the region: how many of the line feeds moved
        // the cursor before it was stopped here cannot be told.
        line
    } else {
        top
    }
}

/// Cuts image sequences out of a terminal's output and puts the images in
/// its grid. Feed it every chunk of output through [`Self::filter`], hand the
/// parser what comes out, then call [`Self::parsed`].
pub struct ImageOutputFilter {
    /// Here because all of a program's output comes through this filter,
    /// whether or not pictures are shown.
    keyboard: KeyboardPushGuard,
    sequences: SequenceFilter,
    placer: ImagePlacer,
}

impl ImageOutputFilter {
    /// `reply` sends an answer to the program whose output this is.
    pub fn new(images: Arc<TerminalImages>, reply: impl Fn(Vec<u8>) + Send + 'static) -> Self {
        Self {
            keyboard: KeyboardPushGuard::default(),
            sequences: SequenceFilter::default(),
            placer: ImagePlacer {
                images,
                kitty_chunks: KittyChunks::default(),
                iterm_multipart: ItermMultipart::default(),
                pending_anchors: VecDeque::new(),
                next_anchor: 0,
                emitted: 0,
                output_start: 0,
                line_feeds: 0,
                filled_cells: 0,
                output_counted: 0,
                changed_without_output: false,
                decode_budget: DecodeBudget::new(Instant::now()),
                delete_budget: DecodeBudget::new(Instant::now()),
                reply: Box::new(reply),
            },
        }
    }

    /// Appends to `output` what the parser is to be handed in place of
    /// `bytes`. Images are decoded here, so this is not to be called with
    /// the terminal locked. They are dropped once decoding has taken its share
    /// of this thread's time, until it may have more.
    pub fn filter(&mut self, bytes: &[u8], output: &mut Vec<u8>) {
        let bytes = self.keyboard.feed(bytes);
        let bytes = bytes.as_ref();
        let placer = &mut self.placer;
        placer.output_start = output.len();
        placer.output_counted = output.len();
        placer.line_feeds = 0;
        placer.filled_cells = 0;
        if !placer.images.is_enabled() {
            placer.iterm_multipart.abandon();
            placer.kitty_chunks.abandon();
        }
        // Turned off, the sequences go to the parser, which drops them. One
        // that was already being read is finished first, or its end would be
        // drawn as text.
        if !placer.images.is_enabled() && !self.sequences.is_inside_sequence() {
            output.extend_from_slice(bytes);
            self.sequences.bypassed();
        } else {
            self.sequences.feed(bytes, output, &mut |sequence, output| {
                placer.on_sequence(sequence, output)
            });
        }
        placer.count_output(output.len());
        placer.emitted += (output.len() - placer.output_start) as u64;
    }

    /// Call when the program whose output this is has ended.
    pub fn program_ended(&mut self) {
        self.placer.iterm_multipart.abandon();
        self.placer.kitty_chunks.abandon();
    }

    /// Call once the parser has been handed everything [`Self::filter`]
    /// appended, with how many of the last bytes it is holding back for a
    /// synchronized update. True when what the terminal shows changed though
    /// nothing was appended for the parser, so that a redraw is still due.
    pub fn parsed<T>(&mut self, term: &mut Term<T>, held_back: usize) -> bool {
        self.placer.expand_anchors(term, held_back);
        std::mem::take(&mut self.placer.changed_without_output)
    }
}

impl<T> OutputFilter<T> for ImageOutputFilter {
    fn filter(&mut self, bytes: &[u8], output: &mut Vec<u8>) {
        ImageOutputFilter::filter(self, bytes, output);
    }

    fn parsed(&mut self, terminal: &mut Term<T>, held_back: usize) -> bool {
        ImageOutputFilter::parsed(self, terminal, held_back)
    }
}

#[cfg(test)]
pub(crate) mod tests;
