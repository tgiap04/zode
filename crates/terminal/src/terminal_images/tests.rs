use alacritty_terminal::event::VoidListener;
use alacritty_terminal::term::Config;
use alacritty_terminal::vte::ansi::{Processor, StdSyncHandler};

use super::image_decoding::test_images::base64;
pub(crate) use super::image_decoding::test_images::png;
use super::*;

struct Size {
    columns: usize,
    lines: usize,
}

impl alacritty_terminal::grid::Dimensions for Size {
    fn total_lines(&self) -> usize {
        self.lines
    }
    fn screen_lines(&self) -> usize {
        self.lines
    }
    fn columns(&self) -> usize {
        self.columns
    }
}

/// A terminal of 10 by 20 pixel cells with the image filter in front of its
/// parser, as the event loop wires them.
struct TestTerminal {
    term: Term<VoidListener>,
    parser: Processor<StdSyncHandler>,
    filter: ImageOutputFilter,
    images: Arc<TerminalImages>,
    replies: Arc<Mutex<Vec<String>>>,
}

impl TestTerminal {
    fn new(columns: usize, lines: usize) -> Self {
        let images = TerminalImages::new(true);
        images.set_metrics(CellMetrics {
            cell_width: 10.0,
            cell_height: 20.0,
            columns: columns as u32,
            rows: lines as u32,
        });
        let replies = Arc::new(Mutex::new(Vec::new()));
        let filter = ImageOutputFilter::new(images.clone(), {
            let replies = replies.clone();
            move |reply| {
                replies
                    .lock()
                    .push(String::from_utf8_lossy(&reply).into_owned())
            }
        });
        Self {
            term: Term::new(Config::default(), &Size { columns, lines }, VoidListener),
            parser: Processor::new(),
            filter,
            images,
            replies,
        }
    }

    fn feed(&mut self, bytes: impl AsRef<[u8]>) {
        let mut output = Vec::new();
        self.filter.filter(bytes.as_ref(), &mut output);
        self.parser.advance(&mut self.term, &output);
        self.filter
            .parsed(&mut self.term, self.parser.sync_bytes_count());
    }

    fn image_cell(&self, line: i32, column: usize) -> Option<ImageCell> {
        ImageCell::of(&self.term.grid()[Line(line)][Column(column)])
    }

    /// The part of the image each cell of `line` shows, `..` for a cell that
    /// shows none.
    fn image_row(&self, line: i32) -> String {
        (0..self.term.columns())
            .map(|column| match self.image_cell(line, column) {
                Some(cell) => format!("{}{}", cell.column, cell.row),
                None => "..".to_string(),
            })
            .collect::<Vec<_>>()
            .join(" ")
    }

    fn text(&self, line: i32) -> String {
        (0..self.term.columns())
            .map(|column| self.term.grid()[Line(line)][Column(column)].c)
            .collect::<String>()
            .trim_end()
            .to_string()
    }

    /// How many cells show part of an image, scrollback included.
    fn image_cell_count(&self) -> usize {
        (self.term.topmost_line().0..self.term.screen_lines() as i32)
            .flat_map(|line| (0..self.term.columns()).map(move |column| (line, column)))
            .filter(|(line, column)| self.image_cell(*line, *column).is_some())
            .count()
    }

    fn cursor(&self) -> (i32, usize) {
        let point = self.term.grid().cursor.point;
        (point.line.0, point.column.0)
    }

    /// The rectangles the screen's image cells are drawn as, each as
    /// `(line, column, columns, rows, image_column, image_row)`.
    fn slices(&self) -> Vec<(i32, usize, usize, usize, u32, u32)> {
        let grid = self.term.grid();
        let cells = (0..self.term.screen_lines() as i32).flat_map(|line| {
            (0..self.term.columns())
                .map(move |column| (line, column, &grid[Line(line)][Column(column)]))
        });
        image_slices(cells)
            .into_iter()
            .map(|slice| {
                (
                    slice.line,
                    slice.column,
                    slice.columns,
                    slice.rows,
                    slice.image_column,
                    slice.image_row,
                )
            })
            .collect()
    }

    fn take_replies(&self) -> Vec<String> {
        std::mem::take(&mut self.replies.lock())
    }
}

pub(crate) fn iterm_file(width: u32, height: u32) -> String {
    format!(
        "\x1b]1337;File=inline=1:{}\x07",
        base64(&png(width, height, [200, 100, 50, 255]))
    )
}

pub(crate) fn kitty_png(control: &str, width: u32, height: u32) -> String {
    format!(
        "\x1b_G{control};{}\x1b\\",
        base64(&png(width, height, [200, 100, 50, 255]))
    )
}

#[test]
fn an_image_takes_the_cells_under_it_from_the_cursor_and_text_goes_on_after_it() {
    let mut terminal = TestTerminal::new(8, 4);
    // 20 by 40 pixels is two cells by two.
    terminal.feed(format!("ab{}cd", iterm_file(20, 40)));

    assert_eq!(terminal.image_row(0), ".. .. 00 10 .. .. .. ..");
    assert_eq!(terminal.image_row(1), ".. .. 01 11 .. .. .. ..");
    assert_eq!(terminal.image_row(2), ".. .. .. .. .. .. .. ..");
    assert_eq!(terminal.text(0), "ab");
    assert_eq!(terminal.text(1), "    cd");
    assert_eq!(terminal.cursor(), (1, 6));

    let placement = terminal.image_cell(0, 2).expect("an image cell").placement;
    let placed = terminal.images.placement(placement).expect("stored");
    assert_eq!((placed.columns, placed.rows), (2.0, 2.0));
    // Red and blue change places for the renderer.
    assert_eq!(
        placed.image.as_bytes(0).map(|bytes| &bytes[..4]),
        Some(&[50, 100, 200, 255][..])
    );
}

/// `file` as iTerm2 sends a large one: announced, in pieces, then closed.
pub(crate) fn iterm_multipart(announced: u64, file: &[u8]) -> (String, String) {
    let mut parts = format!("\x1b]1337;MultipartFile=inline=1;size={announced}\x07");
    let data = base64(file);
    let mut rest = data.as_str();
    while !rest.is_empty() {
        let (part, after) = rest.split_at(rest.len().min(7));
        parts.push_str(&format!("\x1b]1337;FilePart={part}\x07"));
        rest = after;
    }
    (parts, "\x1b]1337;FileEnd\x07".to_string())
}

#[test]
fn a_picture_sent_in_parts_is_drawn_where_its_end_arrives() {
    let mut terminal = TestTerminal::new(8, 4);
    let file = png(20, 40, [200, 100, 50, 255]);
    let (parts, end) = iterm_multipart(file.len() as u64, &file);

    terminal.feed(format!("ab{parts}"));
    assert!(terminal.images.state.lock().images.is_empty());
    terminal.feed(format!("{end}cd{end}"));
    assert_eq!(terminal.images.state.lock().images.len(), 1);
    assert_eq!(terminal.image_row(0), ".. .. 00 10 .. .. .. ..");
    assert_eq!(terminal.image_row(1), ".. .. 01 11 .. .. .. ..");
    assert_eq!(terminal.text(1), "    cd");
}

#[test]
fn a_picture_in_parts_that_is_over_the_limit_is_not_drawn() {
    let file = png(10, 20, [1, 2, 3, 255]);
    // Announced as more than one picture may be.
    let mut terminal = TestTerminal::new(8, 4);
    let (parts, end) = iterm_multipart(9 * 1024 * 1024, &file);
    terminal.feed(format!("{parts}{end}text"));
    assert!(terminal.images.state.lock().images.is_empty());
    assert_eq!(terminal.text(0), "text");

    // Announced as small, then sent as more than that. A PNG reader stops at
    // the end of the picture and a length in threes has no padding, so only
    // the bound keeps this from being drawn.
    let mut padded = file;
    padded.resize(padded.len().next_multiple_of(3), 0);
    let mut terminal = TestTerminal::new(8, 4);
    let (parts, end) = iterm_multipart(3, &padded);
    let megabyte = "A".repeat(1024 * 1024);
    terminal.feed(parts);
    for _ in 0..9 {
        terminal.feed(format!("\x1b]1337;FilePart={megabyte}\x07"));
    }
    terminal.feed(format!("{end}text"));
    assert!(terminal.images.state.lock().images.is_empty());
    assert_eq!(terminal.text(0), "text");
}

#[test]
fn a_part_or_an_end_with_nothing_open_changes_nothing() {
    let mut terminal = TestTerminal::new(8, 4);
    let picture = base64(&png(10, 20, [1, 2, 3, 255]));
    terminal.feed(format!(
        "a\x1b]1337;FilePart={picture}\x07b\x1b]1337;FileEnd\x07c"
    ));
    assert_eq!(terminal.text(0), "abc");
    assert!(terminal.images.state.lock().images.is_empty());
    // An end right after the announcement is a file with nothing in it.
    terminal.feed("\x1b]1337;MultipartFile=inline=1\x07\x1b]1337;FileEnd\x07d");
    assert_eq!(terminal.text(0), "abcd");
    assert!(terminal.images.state.lock().images.is_empty());
}

#[test]
fn each_terminal_has_a_transfer_of_its_own_and_drops_it_when_pictures_go_off() {
    let file = png(10, 20, [1, 2, 3, 255]);
    let (parts, end) = iterm_multipart(file.len() as u64, &file);
    let mut first = TestTerminal::new(8, 4);
    let mut second = TestTerminal::new(8, 4);
    first.feed(&parts);
    second.feed(&end);
    assert!(second.images.state.lock().images.is_empty());
    first.feed(&end);
    assert_eq!(first.image_row(0), "00 .. .. .. .. .. .. ..");

    second.feed(&parts);
    second.images.set_enabled(false);
    second.feed("text");
    second.images.set_enabled(true);
    second.feed(&end);
    assert!(second.images.state.lock().images.is_empty());
}

#[test]
fn a_transfer_never_ended_is_dropped_by_what_arrives_in_between() {
    let file = png(10, 20, [1, 2, 3, 255]);
    let (parts, end) = iterm_multipart(file.len() as u64, &file);
    let added_by_the_end = |between: &[&str]| {
        let mut terminal = TestTerminal::new(8, 4);
        terminal.feed(&parts);
        for chunk in between {
            terminal.feed(chunk);
        }
        let before = terminal.images.state.lock().images.len();
        terminal.feed(&end);
        terminal.images.state.lock().images.len() - before
    };

    // A line or two of output does not end it.
    assert_eq!(added_by_the_end(&["sending \x1b[31mnow\x1b[0m\r\n"]), 1);
    // A reset, however the output is cut.
    assert_eq!(added_by_the_end(&["\x1bc"]), 0, "reset");
    assert_eq!(added_by_the_end(&["\x1b", "c"]), 0, "cut reset");
    // Another picture, of each protocol, or a command about one.
    assert_eq!(added_by_the_end(&[&iterm_file(10, 20)]), 0, "iTerm2");
    assert_eq!(added_by_the_end(&["\x1bPq~\x1b\\"]), 0, "Sixel");
    assert_eq!(added_by_the_end(&["\x1b_Ga=d\x1b\\"]), 0, "Kitty");
    // More output than would come between the parts of one file.
    let output = "x".repeat(64 * 1024);
    assert_eq!(added_by_the_end(&[&output]), 0, "output");
    let halves = [&output[..10 * 1024], &output[..10 * 1024]];
    assert_eq!(added_by_the_end(&halves), 0, "output in chunks");

    // The same in one piece of output with the parts and the end.
    let mut terminal = TestTerminal::new(8, 4);
    terminal.feed(format!("{parts}{output}{end}"));
    assert!(terminal.images.state.lock().images.is_empty());
}

#[test]
fn an_image_at_the_bottom_scrolls_the_screen_and_keeps_all_of_its_rows() {
    let mut terminal = TestTerminal::new(4, 3);
    terminal.feed(format!("\x1b[3;1Hx\r{}", iterm_file(10, 80)));

    // Four rows on a three-line screen: the first is in the scrollback.
    assert_eq!(terminal.image_row(-1), "00 .. .. ..");
    assert_eq!(terminal.image_row(0), "01 .. .. ..");
    assert_eq!(terminal.image_row(1), "02 .. .. ..");
    assert_eq!(terminal.image_row(2), "03 .. .. ..");
    assert_eq!(terminal.cursor(), (2, 1));
}

#[test]
fn an_image_is_cut_off_at_the_right_edge() {
    let mut terminal = TestTerminal::new(4, 3);
    terminal.feed(format!("abc{}", iterm_file(20, 20)));
    assert_eq!(terminal.image_row(0), ".. .. .. 00");
    assert_eq!(terminal.text(0), "abc");
}

#[test]
fn a_sixel_picture_leaves_the_cursor_below_it() {
    let mut terminal = TestTerminal::new(6, 4);
    // Eleven columns of two bands: 11 by 12 pixels, two cells by one.
    terminal.feed("a\x1bPq#1;2;100;0;0#1!11~-!11~\x1b\\b");

    assert_eq!(terminal.image_row(0), ".. 00 10 .. .. ..");
    assert_eq!(terminal.image_row(1), ".. .. .. .. .. ..");
    assert_eq!(terminal.text(1), " b");
    assert_eq!(terminal.cursor(), (1, 2));
}

#[test]
fn text_written_over_an_image_replaces_its_cells() {
    let mut terminal = TestTerminal::new(6, 3);
    terminal.feed(iterm_file(30, 20));
    assert_eq!(terminal.image_row(0), "00 10 20 .. .. ..");

    terminal.feed("\x1b[1;2Hx");
    assert_eq!(terminal.image_row(0), "00 .. 20 .. .. ..");
    terminal.feed("\x1b[2K");
    assert_eq!(terminal.image_row(0), ".. .. .. .. .. ..");
}

#[test]
fn an_image_keeps_its_place_through_a_synchronized_update() {
    let mut terminal = TestTerminal::new(6, 3);
    // The update holds the cursor move and the image back together.
    terminal.feed(format!("\x1b[?2026h\x1b[2;3H{}", iterm_file(10, 20)));
    assert_eq!(terminal.image_row(1), ".. .. .. .. .. ..");

    terminal.feed("\x1b[?2026l");
    assert_eq!(terminal.image_row(1), ".. .. 00 .. .. ..");
    assert_eq!(terminal.cursor(), (1, 3));
}

#[test]
fn half_a_wide_character_beside_an_image_is_cleared() {
    let mut terminal = TestTerminal::new(6, 3);
    // Wide characters in cells 0-1 and 2-3 of the second line; the image
    // goes over cells 1-2 of the first two lines. The terminal itself tidies
    // up around the anchor, so it is the second line that tells.
    terminal.feed(format!(
        "\x1b[2;1H\u{4e00}\u{4e8c}\x1b[1;2H{}",
        iterm_file(20, 40)
    ));

    assert_eq!(terminal.image_row(1), ".. 01 11 .. .. ..");
    let row = &terminal.term.grid()[Line(1)];
    assert_eq!(row[Column(0)].c, ' ');
    assert!(!row[Column(0)].flags.contains(Flags::WIDE_CHAR));
    assert!(!row[Column(3)].flags.contains(Flags::WIDE_CHAR_SPACER));
}

#[test]
fn an_anchor_that_was_overwritten_before_it_was_seen_drops_its_placement() {
    let mut terminal = TestTerminal::new(6, 3);
    let mut output = Vec::new();
    terminal
        .filter
        .filter(iterm_file(10, 20).as_bytes(), &mut output);
    // The program erases the line in the same chunk of output.
    output.extend_from_slice(b"\x1b[2K");
    terminal.parser.advance(&mut terminal.term, &output);
    terminal.filter.parsed(&mut terminal.term, 0);

    assert_eq!(terminal.image_row(0), ".. .. .. .. .. ..");
    assert!(terminal.images.placement(1).is_none());
}

#[test]
fn nothing_but_this_module_can_make_an_image_cell() {
    let mut terminal = TestTerminal::new(6, 2);
    // Every underline in turn, with the colours an image cell would have.
    terminal
        .feed("\x1b[38;2;0;0;1;48;2;0;0;0m\x1b[4:3m\x1b[4:4m \x1b[4:4m\x1b[4:3m \x1b[4m\x1b[21m ");
    for column in 0..3 {
        assert_eq!(terminal.image_cell(0, column), None, "{column}");
    }
}

#[test]
fn an_image_cell_holds_the_largest_placement_and_position() {
    for cell in [
        ImageCell {
            placement: MAX_PLACEMENT,
            column: POSITION_MASK,
            row: POSITION_MASK,
        },
        ImageCell {
            placement: 1,
            column: 0,
            row: 0,
        },
    ] {
        assert_eq!(ImageCell::of(&cell.to_cell()), Some(cell));
    }
    assert_eq!(ImageCell::of(&Cell::default()), None);
    // The cell reads as a space, which is what a copy of it gives.
    assert_eq!(
        ImageCell {
            placement: 7,
            column: 3,
            row: 2
        }
        .to_cell()
        .c,
        ' '
    );
}

#[test]
fn turned_off_the_output_reaches_the_parser_untouched_and_nothing_is_kept() {
    let mut terminal = TestTerminal::new(8, 3);
    terminal.images.set_enabled(false);
    let sequence = iterm_file(20, 20);

    let mut output = Vec::new();
    terminal
        .filter
        .filter(format!("ab{sequence}cd").as_bytes(), &mut output);
    assert_eq!(output, format!("ab{sequence}cd").as_bytes());

    terminal.feed(format!("ab{sequence}cd"));
    assert_eq!(terminal.text(0), "abcd");
    assert_eq!(terminal.image_row(0), ".. .. .. .. .. .. .. ..");
    assert!(terminal.images.placement(1).is_none());
}

#[test]
fn turning_it_off_inside_a_sequence_still_swallows_the_rest_of_that_sequence() {
    let mut terminal = TestTerminal::new(8, 3);
    let sequence = iterm_file(20, 20);
    let (start, end) = sequence.split_at(sequence.len() / 2);

    terminal.feed(format!("ab{start}"));
    terminal.images.set_enabled(false);
    terminal.feed(format!("{end}cd"));

    assert_eq!(terminal.text(0), "abcd");
    assert_eq!(terminal.image_row(0), ".. .. .. .. .. .. .. ..");
}

#[test]
fn a_kitty_image_sent_and_shown_at_once_is_answered_and_leaves_the_cursor_after_it() {
    let mut terminal = TestTerminal::new(8, 4);
    terminal.feed(kitty_png("a=T,f=100,i=5", 20, 40));

    assert_eq!(terminal.image_row(0), "00 10 .. .. .. .. .. ..");
    assert_eq!(terminal.image_row(1), "01 11 .. .. .. .. .. ..");
    assert_eq!(terminal.cursor(), (1, 2));
    assert_eq!(terminal.take_replies(), ["\x1b_Gi=5;OK\x1b\\"]);
}

#[test]
fn a_kitty_image_can_be_shown_again_resized_and_without_moving_the_cursor() {
    let mut terminal = TestTerminal::new(8, 4);
    terminal.feed(kitty_png("a=t,f=100,i=5,q=1", 20, 40));
    assert_eq!(terminal.image_row(0), ".. .. .. .. .. .. .. ..");
    assert_eq!(terminal.take_replies(), Vec::<String>::new());

    terminal.feed("\x1b[2;3H\x1b_Ga=p,i=5,c=4,r=1,C=1\x1b\\");
    assert_eq!(terminal.image_row(1), ".. .. 00 10 20 30 .. ..");
    assert_eq!(terminal.cursor(), (1, 2));
    assert_eq!(terminal.take_replies(), ["\x1b_Gi=5;OK\x1b\\"]);

    let placement = terminal.image_cell(1, 2).expect("an image cell").placement;
    let placed = terminal.images.placement(placement).expect("stored");
    assert_eq!((placed.columns, placed.rows), (4.0, 1.0));
}

#[test]
fn showing_a_kitty_image_that_was_never_sent_is_an_error() {
    let mut terminal = TestTerminal::new(8, 4);
    terminal.feed("\x1b_Ga=p,i=9\x1b\\");
    assert_eq!(
        terminal.take_replies(),
        ["\x1b_Gi=9;ENOENT:no image has that id\x1b\\"]
    );
    terminal.feed("\x1b_Ga=p\x1b\\");
    assert_eq!(terminal.take_replies(), Vec::<String>::new());
}

#[test]
fn a_kitty_query_is_answered_without_keeping_or_showing_anything() {
    let mut terminal = TestTerminal::new(8, 4);
    terminal.feed("\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\");
    assert_eq!(terminal.take_replies(), ["\x1b_Gi=31;OK\x1b\\"]);
    assert_eq!(terminal.image_row(0), ".. .. .. .. .. .. .. ..");
    terminal.feed("\x1b_Ga=p,i=31,q=2\x1b\\");
    assert_eq!(terminal.image_row(0), ".. .. .. .. .. .. .. ..");

    // A medium that would read a file of this machine is refused.
    terminal.feed("\x1b_Gi=32,s=1,v=1,a=q,t=f;L2V0Yy9wYXNzd2Q=\x1b\\");
    let replies = terminal.take_replies();
    assert_eq!(replies.len(), 1);
    assert!(replies[0].starts_with("\x1b_Gi=32;EINVAL:"), "{replies:?}");
}

#[test]
fn a_kitty_placement_by_unicode_placeholders_is_refused() {
    // Such a program prints the placeholder characters itself. Told that all
    // went well, it leaves them standing where no picture is ever drawn.
    let refusal = "\x1b_Gi=5;EINVAL:Unicode placeholders are not supported\x1b\\";
    let mut terminal = TestTerminal::new(8, 4);
    terminal.feed(kitty_png("a=T,U=1,f=100,i=5,c=2,r=2", 20, 40));
    assert_eq!(terminal.take_replies(), [refusal]);
    assert_eq!(terminal.image_row(0), ".. .. .. .. .. .. .. ..");

    // The picture itself was taken, so it can still be shown at the cursor.
    terminal.feed("\x1b_Ga=p,U=1,i=5\x1b\\");
    assert_eq!(terminal.take_replies(), [refusal]);
    terminal.feed("\x1b_Ga=p,i=5,q=1\x1b\\");
    assert_eq!(terminal.image_row(0), "00 10 .. .. .. .. .. ..");

    // One with no name to be shown by later is not held on to.
    let mut terminal = TestTerminal::new(8, 4);
    terminal.feed(kitty_png("a=T,U=1,f=100", 20, 40));
    assert!(terminal.images.state.lock().images.is_empty());
}

#[test]
fn a_kitty_image_sent_in_chunks_is_shown_once_its_last_chunk_is_in() {
    let mut terminal = TestTerminal::new(8, 4);
    let data = base64(&png(10, 20, [1, 2, 3, 255]));
    let (first, rest) = data.split_at(8);
    let (second, third) = rest.split_at(8);

    terminal.feed(format!("\x1b_Ga=T,f=100,i=2,m=1;{first}\x1b\\"));
    terminal.feed(format!("\x1b_Gm=1;{second}\x1b\\"));
    assert_eq!(terminal.image_row(0), ".. .. .. .. .. .. .. ..");
    terminal.feed(format!("\x1b_Gm=0;{third}\x1b\\"));
    assert_eq!(terminal.image_row(0), "00 .. .. .. .. .. .. ..");
    assert_eq!(terminal.take_replies(), ["\x1b_Gi=2;OK\x1b\\"]);
}

#[test]
fn a_numbered_kitty_image_is_given_a_name_to_use_afterwards() {
    let mut terminal = TestTerminal::new(8, 4);
    terminal.feed(kitty_png("a=t,f=100,I=3", 10, 20));
    assert_eq!(terminal.take_replies(), ["\x1b_Gi=2147483651,I=3;OK\x1b\\"]);

    terminal.feed("\x1b_Ga=p,i=2147483651,q=1\x1b\\");
    assert_eq!(terminal.image_row(0), "00 .. .. .. .. .. .. ..");
}

#[test]
fn deleting_kitty_placements_keeps_the_data_unless_asked_to_free_it() {
    let mut terminal = TestTerminal::new(8, 4);
    terminal.feed(kitty_png("a=T,f=100,i=5,q=1", 10, 20));
    terminal.feed(kitty_png("a=T,f=100,q=1", 10, 20));
    let named = terminal.image_cell(0, 0).expect("an image cell").placement;
    let unnamed = terminal.image_cell(0, 1).expect("an image cell").placement;

    // The cells stay, and show nothing.
    terminal.feed("\x1b_Ga=d\x1b\\");
    assert!(terminal.images.placement(named).is_none());
    assert!(terminal.images.placement(unnamed).is_none());
    // The image without a name could never be shown again, so it went too.
    assert_eq!(terminal.images.state.lock().images.len(), 1);

    terminal.feed("\x1b_Ga=p,i=5,q=1\x1b\\");
    let shown_again = terminal.image_cell(0, 2).expect("an image cell").placement;
    assert!(terminal.images.placement(shown_again).is_some());

    terminal.feed("\x1b_Ga=d,d=I,i=5\x1b\\");
    assert!(terminal.images.placement(shown_again).is_none());
    assert_eq!(terminal.images.state.lock().images.len(), 0);
    terminal.feed("\x1b_Ga=p,i=5\x1b\\");
    assert_eq!(
        terminal.take_replies(),
        ["\x1b_Gi=5;ENOENT:no image has that id\x1b\\"]
    );
}

#[test]
fn sending_a_kitty_image_under_a_name_in_use_replaces_the_old_one() {
    let mut terminal = TestTerminal::new(8, 4);
    terminal.feed(kitty_png("a=T,f=100,i=5,q=1", 10, 20));
    let old = terminal.image_cell(0, 0).expect("an image cell").placement;

    terminal.feed(kitty_png("a=t,f=100,i=5,q=1", 20, 20));
    assert!(terminal.images.placement(old).is_none());
    assert_eq!(
        terminal.images.kitty_image(5).map(|(_, width, _)| width),
        Some(20)
    );
    assert_eq!(terminal.images.state.lock().images.len(), 1);
}

#[test]
fn the_oldest_images_go_once_the_terminal_holds_more_than_it_may() {
    let images = TerminalImages::new(true);
    let extent = ImageExtent {
        columns: 1,
        rows: 1,
        width: 1.0,
        height: 1.0,
    };
    // Three images of 12 MB each: the third takes the total past 32 MB.
    let mut placements = Vec::new();
    for _ in 0..3 {
        let decoded = DecodedImage::from_rgba(2000, 1500, vec![0; 12_000_000]).expect("an image");
        let image = images.add(decoded, None).expect("kept");
        placements.push(images.place(image, extent).expect("placed"));
    }

    assert!(images.placement(placements[0]).is_none());
    assert!(images.placement(placements[1]).is_some());
    assert!(images.placement(placements[2]).is_some());
    assert_eq!(images.state.lock().decoded_bytes, 24_000_000);

    // An image as large as the whole allowance is kept on its own.
    let decoded = DecodedImage::from_rgba(4000, 2000, vec![0; 32_000_000]).expect("an image");
    let image = images.add(decoded, None).expect("kept");
    let largest = images.place(image, extent).expect("placed");
    assert!(images.placement(largest).is_some());
    assert!(images.placement(placements[2]).is_none());
    assert_eq!(images.state.lock().decoded_bytes, 32_000_000);

    images.clear();
    assert!(images.placement(largest).is_none());
    assert_eq!(images.state.lock().decoded_bytes, 0);
}

#[test]
fn only_an_image_a_window_drew_is_handed_back_to_be_released() {
    let images = TerminalImages::new(true);
    let extent = ImageExtent {
        columns: 1,
        rows: 1,
        width: 1.0,
        height: 1.0,
    };
    let add = || {
        let decoded = DecodedImage::from_rgba(2000, 1500, vec![0; 12_000_000]).expect("an image");
        let image = images.add(decoded, None).expect("kept");
        images.place(image, extent).expect("placed")
    };
    let drawn = add();
    let never_drawn = add();
    let drawn_image = images.placement_to_draw(drawn).expect("placed").image;
    assert!(images.placement(never_drawn).is_some());

    // Two more push both out. Nobody has to come for the one no window
    // holds: a terminal that is not on screen is never asked.
    add();
    let last = add();
    let dropped = images.take_dropped();
    assert_eq!(dropped.len(), 1);
    assert!(Arc::ptr_eq(&dropped[0], &drawn_image));
    assert_eq!(images.take_dropped().len(), 0);

    images.placement_to_draw(last).expect("placed");
    assert_eq!(images.clear().len(), 1);
}

#[test]
fn a_terminal_keeps_only_so_many_images_however_small() {
    let images = TerminalImages::new(true);
    let extent = ImageExtent {
        columns: 1,
        rows: 1,
        width: 1.0,
        height: 1.0,
    };
    let mut placements = Vec::new();
    for _ in 0..=MAX_IMAGES {
        let decoded = DecodedImage::from_rgba(1, 1, vec![0; 4]).expect("an image");
        let image = images.add(decoded, None).expect("kept");
        placements.push(images.place(image, extent).expect("placed"));
    }
    assert_eq!(images.state.lock().images.len(), MAX_IMAGES);
    assert!(images.placement(placements[0]).is_none());
    assert!(images.placement(placements[1]).is_some());
    assert_eq!(images.state.lock().placements.len(), MAX_IMAGES);
}

#[test]
fn showing_one_image_over_and_over_keeps_only_its_latest_placements() {
    let images = TerminalImages::new(true);
    let extent = ImageExtent {
        columns: 1,
        rows: 1,
        width: 1.0,
        height: 1.0,
    };
    let decoded = DecodedImage::from_rgba(1, 1, vec![0; 4]).expect("an image");
    let image = images.add(decoded, Some(1)).expect("kept");
    let first = images.place(image, extent).expect("placed");
    let mut last = first;
    for _ in 0..MAX_PLACEMENTS_PER_IMAGE {
        last = images.place(image, extent).expect("placed");
    }
    assert!(images.placement(first).is_none());
    assert!(images.placement(last).is_some());
    assert_eq!(
        images.state.lock().placements.len(),
        MAX_PLACEMENTS_PER_IMAGE
    );
}

#[test]
fn the_cells_of_an_image_are_drawn_as_one_rectangle() {
    let mut terminal = TestTerminal::new(8, 4);
    assert_eq!(terminal.slices(), []);

    terminal.feed(format!("ab{}", iterm_file(30, 60)));
    assert_eq!(terminal.slices(), [(0, 2, 3, 3, 0, 0)]);
}

#[test]
fn an_image_with_text_written_into_it_is_drawn_around_the_text() {
    let mut terminal = TestTerminal::new(8, 4);
    terminal.feed(iterm_file(30, 60));
    terminal.feed("\x1b[2;2Hx");

    // The rows above and below the letter whole, and what is left and right
    // of it in its own row.
    assert_eq!(
        terminal.slices(),
        [
            (0, 0, 3, 1, 0, 0),
            (1, 0, 1, 1, 0, 1),
            (1, 2, 1, 1, 2, 1),
            (2, 0, 3, 1, 0, 2)
        ]
    );

    // A column cut out from top to bottom leaves two rectangles.
    terminal.feed("\x1b[1;2Hx\x1b[3;2Hx");
    assert_eq!(terminal.slices(), [(0, 0, 1, 3, 0, 0), (0, 2, 1, 3, 2, 0)]);
}

#[test]
fn an_image_partly_scrolled_off_is_drawn_from_the_row_that_is_still_there() {
    let mut terminal = TestTerminal::new(4, 3);
    terminal.feed(format!("\x1b[3;1Hx\r{}", iterm_file(20, 80)));
    // Its first row is in the scrollback; the screen starts at its second.
    assert_eq!(terminal.slices(), [(0, 0, 2, 3, 0, 1)]);
}

#[test]
fn two_images_side_by_side_and_one_shown_twice_stay_apart() {
    let mut terminal = TestTerminal::new(8, 4);
    terminal.feed(kitty_png("a=T,f=100,i=5,q=1", 20, 20));
    terminal.feed("\x1b_Ga=p,i=5,q=1\x1b\\");
    assert_eq!(terminal.slices(), [(0, 0, 2, 1, 0, 0), (0, 2, 2, 1, 0, 0)]);
}

#[test]
fn an_image_taller_than_a_screen_that_keeps_no_history_shows_its_last_rows() {
    let mut terminal = TestTerminal::new(4, 4);
    // The alternate screen: what scrolls off its top is gone.
    terminal.feed("\x1b[?1049h");
    // Two cells by six on a screen of four lines.
    terminal.feed(iterm_file(20, 120));

    assert_eq!(terminal.image_row(0), "02 12 .. ..");
    assert_eq!(terminal.image_row(1), "03 13 .. ..");
    assert_eq!(terminal.image_row(2), "04 14 .. ..");
    assert_eq!(terminal.image_row(3), "05 15 .. ..");
    assert_eq!(terminal.cursor(), (3, 2));
}

#[test]
fn an_image_is_shown_when_one_synchronized_update_follows_another_at_once() {
    let mut terminal = TestTerminal::new(12, 3);
    // The first update ends, and the second begins, in one chunk of output:
    // the image is on the screen although an update is being held back.
    terminal.feed(format!(
        "\x1b[?2026h{}\x1b[?2026l\x1b[?2026hlater",
        iterm_file(10, 20)
    ));
    assert_eq!(terminal.image_row(0), "00 .. .. .. .. .. .. .. .. .. .. ..");
    assert_eq!(terminal.text(0), "");

    // An image the second update holds back is not given up on meanwhile.
    terminal.feed(iterm_file(10, 20));
    terminal.feed("more");
    assert_eq!(terminal.image_row(0), "00 .. .. .. .. .. .. .. .. .. .. ..");
    terminal.feed("\x1b[?2026l");
    assert_eq!(terminal.text(0), " later more");
    assert_eq!(terminal.image_row(0), "00 .. .. .. .. .. 00 .. .. .. .. ..");
}

#[test]
fn a_later_image_covers_an_earlier_one_where_they_overlap() {
    let mut terminal = TestTerminal::new(6, 4);
    // Two cells by two at the top left, then two by two one cell down and
    // one to the right, in one chunk of output.
    terminal.feed(format!(
        "{}\x1b[2;2H{}",
        iterm_file(20, 40),
        iterm_file(20, 40)
    ));

    let earlier = terminal.image_cell(0, 0).expect("an image cell").placement;
    let later = terminal.image_cell(2, 2).expect("an image cell").placement;
    assert_ne!(earlier, later);
    assert_eq!(
        terminal.image_cell(1, 1),
        Some(ImageCell {
            placement: later,
            column: 0,
            row: 0
        })
    );
    assert_eq!(
        terminal.image_cell(1, 0),
        Some(ImageCell {
            placement: earlier,
            column: 0,
            row: 1
        })
    );
}

#[test]
fn a_kitty_transfer_left_unfinished_does_not_swallow_the_next_command() {
    let mut terminal = TestTerminal::new(8, 4);
    let data = base64(&png(10, 20, [1, 2, 3, 255]));
    let (first, _) = data.split_at(8);
    // The program that sent this was stopped before it sent the rest.
    terminal.feed(format!("\x1b_Ga=T,f=100,i=2,m=1;{first}\x1b\\"));

    terminal.feed(kitty_png("a=T,f=100,i=7", 10, 20));
    assert_eq!(terminal.image_row(0), "00 .. .. .. .. .. .. ..");
    assert_eq!(terminal.take_replies(), ["\x1b_Gi=7;OK\x1b\\"]);
}

#[test]
fn an_image_whose_anchor_was_overwritten_is_let_go_of_unless_it_has_a_name() {
    let mut terminal = TestTerminal::new(6, 3);
    terminal.feed(format!("{}\x1b[2K", iterm_file(10, 20)));
    terminal.feed(format!("{}\x1b[2K", kitty_png("a=T,f=100,i=4,q=1", 10, 20)));

    assert_eq!(terminal.image_row(0), ".. .. .. .. .. ..");
    let state = terminal.images.state.lock();
    assert!(state.placements.is_empty());
    // The named one can still be shown; the other never could be.
    assert_eq!(state.images.len(), 1);
    assert_eq!(state.kitty_images.len(), 1);
}

#[test]
fn deleting_and_replacing_images_asks_for_a_redraw_though_nothing_is_parsed() {
    let mut terminal = TestTerminal::new(8, 4);
    terminal.feed(kitty_png("a=T,f=100,i=5,q=1", 10, 20));

    let mut output = Vec::new();
    terminal.filter.filter(b"\x1b_Ga=d\x1b\\", &mut output);
    assert_eq!(output, b"");
    assert!(terminal.filter.parsed(&mut terminal.term, 0));
    // Only once: nothing changed since.
    assert!(!terminal.filter.parsed(&mut terminal.term, 0));

    // Keeping an image may push one that is on the screen out.
    terminal.filter.filter(
        kitty_png("a=t,f=100,i=6,q=1", 10, 20).as_bytes(),
        &mut output,
    );
    assert_eq!(output, b"");
    assert!(terminal.filter.parsed(&mut terminal.term, 0));

    // So may sending one to be shown through placeholder characters, which
    // prints nothing either: under a name in use it takes the old one's place.
    terminal.feed(kitty_png("a=T,f=100,i=8,q=1", 10, 20));
    output.clear();
    terminal.filter.filter(
        kitty_png("a=T,U=1,f=100,i=8,q=1", 10, 20).as_bytes(),
        &mut output,
    );
    assert_eq!(output, b"");
    assert!(terminal.filter.parsed(&mut terminal.term, 0));

    // A question changes nothing, and text is parsed, which is asked for
    // a redraw by whoever parses it.
    terminal.filter.filter(
        kitty_png("a=q,f=100,i=7,q=1", 10, 20).as_bytes(),
        &mut output,
    );
    terminal.filter.filter(b"text", &mut output);
    assert!(!terminal.filter.parsed(&mut terminal.term, 0));
}

#[test]
fn an_image_there_is_no_anchor_left_for_is_not_kept() {
    let mut terminal = TestTerminal::new(8, 4);
    terminal.feed(kitty_png("a=t,f=100,i=5,q=1", 10, 20));

    // Shown more often than there are anchors, with nothing parsed between.
    let mut output = Vec::new();
    for _ in 0..ANCHOR_COUNT {
        terminal
            .filter
            .filter(b"\x1b_Ga=p,i=5,q=1\x1b\\", &mut output);
    }
    assert_eq!(terminal.images.state.lock().images.len(), 1);

    // One with no name could never be shown later.
    output.clear();
    terminal
        .filter
        .filter(iterm_file(10, 20).as_bytes(), &mut output);
    assert_eq!(output, b"");
    assert_eq!(terminal.images.state.lock().images.len(), 1);
    assert!(terminal.images.kitty_image(5).is_some());
}

#[test]
fn images_scroll_the_terminal_only_so_far_in_one_chunk_of_output() {
    let mut terminal = TestTerminal::new(8, 4);
    terminal.feed(kitty_png("a=t,f=100,i=1,q=1", 10, 20));
    let line_feeds = |output: &[u8]| output.iter().filter(|byte| **byte == b'\n').count();

    // A placement asks for no more rows than the tallest image could need.
    let show_tall = "\x1b_Ga=p,i=1,c=1,r=4095,q=1\x1b\\";
    let mut output = Vec::new();
    terminal.filter.filter(show_tall.as_bytes(), &mut output);
    assert_eq!(line_feeds(&output), 1023);

    let mut output = Vec::new();
    terminal
        .filter
        .filter(show_tall.repeat(3000).as_bytes(), &mut output);
    assert!(line_feeds(&output) <= 4096, "{}", line_feeds(&output));
    assert!(output.len() < 5000, "{}", output.len());

    // The next chunk may scroll again, and what needs no room always fits.
    let mut output = Vec::new();
    let show_in_place = "\x1b_Ga=p,i=1,c=1,r=4095,C=1,q=1\x1b\\";
    terminal.filter.filter(
        format!("{}{show_in_place}", show_tall.repeat(5)).as_bytes(),
        &mut output,
    );
    assert_eq!(line_feeds(&output), 4 * 1023);
    assert_eq!(terminal.filter.placer.pending_anchors.len(), 1 + 4 + 5);
}

#[test]
fn a_picture_that_does_not_fit_in_the_chunk_any_more_is_let_go_of() {
    let mut terminal = TestTerminal::new(8, 4);
    terminal.feed(kitty_png("a=t,f=100,i=1,q=1", 10, 20));
    terminal.feed(format!(
        "{}{}",
        "\x1b_Ga=p,i=1,c=1,r=4095,q=1\x1b\\".repeat(4),
        iterm_file(10, 200)
    ));
    // Only the one with a name to show it by later is kept.
    assert_eq!(terminal.images.state.lock().images.len(), 1);
    assert!(terminal.images.kitty_image(1).is_some());
}

#[test]
fn an_anchor_is_looked_for_only_so_far_above_the_cursor() {
    let mut terminal = TestTerminal::new(4, 3);
    let lines_after = |count: i32| "\r\n".repeat(count as usize);

    // The image's one row, then as many lines as are searched: found.
    terminal.feed(format!(
        "{}{}",
        iterm_file(10, 20),
        lines_after(ANCHOR_SEARCH_LINES)
    ));
    assert!(terminal.image_cell(2 - ANCHOR_SEARCH_LINES, 0).is_some());
    assert_eq!(terminal.images.state.lock().images.len(), 1);

    // One line more, and it is given up on without being kept for ever.
    terminal.feed(format!(
        "{}{}",
        iterm_file(10, 20),
        lines_after(ANCHOR_SEARCH_LINES + 1)
    ));
    assert_eq!(terminal.images.state.lock().placements.len(), 1);
    assert_eq!(terminal.images.state.lock().images.len(), 1);
}

#[test]
fn decoding_stops_once_it_has_had_its_share_of_the_time_and_starts_again_later() {
    let now = Instant::now();
    let mut budget = DecodeBudget::new(now);
    assert!(budget.allows(now));
    budget.spent = DECODE_TIME_PER_WINDOW - Duration::from_millis(1);
    assert!(budget.allows(now));
    budget.spent = DECODE_TIME_PER_WINDOW;
    assert!(!budget.allows(now + DECODE_WINDOW - Duration::from_millis(1)));
    assert!(budget.allows(now + DECODE_WINDOW));
    assert_eq!(budget.spent, Duration::ZERO);
}

#[test]
fn time_spent_decoding_past_a_share_is_paid_back_before_the_next_image() {
    let now = Instant::now();
    let mut budget = DecodeBudget::new(now);
    // One image that took two seconds: eight windows' share.
    budget.spent = Duration::from_secs(2);
    for seconds in 2..8 {
        assert!(
            !budget.allows(now + Duration::from_secs(seconds)),
            "{seconds}"
        );
    }
    assert!(!budget.allows(now + Duration::from_millis(7999)));
    assert!(budget.allows(now + Duration::from_secs(8)));

    // Asked only once it is long over, nothing is left of it either.
    budget.spent = Duration::from_secs(2);
    let much_later = now + Duration::from_secs(1_000_000);
    assert!(budget.allows(much_later));
    assert_eq!(budget.spent, Duration::ZERO);
}

#[test]
fn an_image_that_arrives_when_decoding_has_had_its_share_is_dropped_and_text_is_kept() {
    let mut terminal = TestTerminal::new(8, 4);
    let spend_all = |terminal: &mut TestTerminal| {
        let budget = &mut terminal.filter.placer.decode_budget;
        budget.window_start = Instant::now();
        budget.spent = DECODE_TIME_PER_WINDOW;
    };

    spend_all(&mut terminal);
    terminal.feed(format!("a{}b", iterm_file(10, 20)));
    terminal.feed("\x1bPq#1;2;100;0;0#1!11~\x1b\\");
    terminal.feed(kitty_png("a=T,f=100,i=3", 10, 20));
    assert_eq!(terminal.image_row(0), ".. .. .. .. .. .. .. ..");
    assert_eq!(terminal.text(0), "ab");
    assert!(terminal.images.state.lock().images.is_empty());
    assert_eq!(
        terminal.take_replies(),
        ["\x1b_Gi=3;EBUSY:too many images at once\x1b\\"]
    );

    // Within its share, it decodes, and what that took is counted.
    terminal.filter.placer.decode_budget.spent = Duration::ZERO;
    terminal.feed(iterm_file(10, 20));
    assert_eq!(terminal.image_row(0), ".. .. 00 .. .. .. .. ..");
    assert!(terminal.filter.placer.decode_budget.spent > Duration::ZERO);
}

#[test]
fn the_time_it_takes_to_keep_an_image_is_counted_as_decoding_is() {
    let mut terminal = TestTerminal::new(8, 4);
    let decoded = DecodedImage::from_rgba(1000, 1000, vec![0; 4_000_000]).expect("an image");
    terminal.filter.placer.keep(decoded, None).expect("kept");
    assert!(terminal.filter.placer.decode_budget.spent > Duration::ZERO);
}

/// Every line of `terminal`, scrollback included, from the top.
fn all_lines(terminal: &TestTerminal) -> Vec<String> {
    (terminal.term.topmost_line().0..terminal.term.screen_lines() as i32)
        .map(|line| terminal.text(line))
        .collect()
}

fn numbered_terminal() -> TestTerminal {
    let mut terminal = TestTerminal::new(12, 10);
    for number in 0..30 {
        terminal.feed(format!("line{number}\r\n"));
    }
    terminal
}

#[test]
fn an_image_taller_than_the_scroll_region_leaves_the_lines_above_the_region_alone() {
    let mut terminal = numbered_terminal();
    // Lines 4 to 7 scroll, and the cursor is on the last of them.
    terminal.feed("\x1b[5;8r\x1b[8;1H");
    let before = all_lines(&terminal);
    terminal.feed(kitty_png("a=T,f=100,i=1,c=2,r=20,q=2", 10, 20));

    let after = all_lines(&terminal);
    let region = before.len() - 6..before.len() - 2;
    assert_eq!(after[..region.start], before[..region.start]);
    assert_eq!(after[region.end..], before[region.end..]);
    // What of it fits in the region is its last rows.
    for (line, row) in (4..8).zip(16..20) {
        assert_eq!(
            terminal.image_cell(line, 0).map(|cell| cell.row),
            Some(row),
            "{line}"
        );
    }
}

#[test]
fn an_image_below_the_scroll_region_covers_no_line_the_cursor_was_not_on() {
    // Nothing scrolls below the region, so a line feed on the last line does
    // nothing at all.
    let mut terminal = numbered_terminal();
    terminal.feed("\x1b[1;4r\x1b[10;1H");
    let before = all_lines(&terminal);
    terminal.feed(kitty_png("a=T,f=100,i=1,c=2,r=20,q=2", 10, 20));
    let after = all_lines(&terminal);
    assert_eq!(after[..after.len() - 1], before[..before.len() - 1]);
    assert_eq!(terminal.image_cell(9, 0).map(|cell| cell.row), Some(19));

    // One that fits is all there.
    let mut terminal = numbered_terminal();
    terminal.feed("\x1b[1;4r\x1b[6;1H");
    terminal.feed(kitty_png("a=T,f=100,i=1,c=2,r=3,q=2", 10, 20));
    for (line, row) in (5..8).zip(0..3) {
        assert_eq!(terminal.image_cell(line, 0).map(|cell| cell.row), Some(row));
    }
}

#[test]
fn an_image_in_a_scroll_region_that_starts_at_the_top_goes_on_in_the_scrollback() {
    let mut terminal = numbered_terminal();
    terminal.feed("\x1b[1;4r\x1b[4;1H");
    terminal.feed(kitty_png("a=T,f=100,i=1,c=2,r=6,q=2", 10, 20));
    for (line, row) in (-2..4).zip(0..6) {
        assert_eq!(terminal.image_cell(line, 0).map(|cell| cell.row), Some(row));
    }
}

#[test]
fn text_after_an_image_is_shown_though_a_sequence_before_it_was_never_finished() {
    let kept = kitty_png("a=t,f=100,i=1,q=2", 10, 20);
    let aborted = "\x1b_Ga=t;AAAA\x18";
    for unfinished in ["\x1b]0;title", "\x1bP+q", "\x1b_other", "\x1b[3", "\x1b"] {
        for cut in [kept.as_str(), aborted] {
            let mut terminal = TestTerminal::new(16, 2);
            terminal.feed(format!("{unfinished}{cut}1mhello"));
            assert_eq!(terminal.text(0), "1mhello", "{unfinished:?} {cut:?}");
        }
        let mut terminal = TestTerminal::new(16, 2);
        terminal.feed(format!("{unfinished}{}hello", iterm_file(10, 20)));
        assert!(terminal.image_cell(0, 0).is_some(), "{unfinished:?}");
        assert_eq!(terminal.text(0), " hello", "{unfinished:?}");
    }

    // The same when the sequence was handed over while images were off.
    let mut terminal = TestTerminal::new(16, 2);
    terminal.feed(&kept);
    terminal.images.set_enabled(false);
    terminal.feed("\x1b]0;title");
    terminal.images.set_enabled(true);
    terminal.feed(format!("{kept}hello"));
    assert_eq!(terminal.text(0), "hello");
}

#[test]
fn a_sixel_picture_ended_by_the_eight_bit_terminator_is_shown_and_so_is_the_text_after_it() {
    let mut terminal = TestTerminal::new(16, 3);
    terminal.feed("\x1bPq#1;2;100;0;0#1!11~\u{9c}hello");
    assert_eq!(
        terminal.image_row(0),
        "00 10 .. .. .. .. .. .. .. .. .. .. .. .. .. .."
    );
    assert_eq!(terminal.text(1), "hello");
}

#[test]
fn a_kitty_image_that_was_not_put_on_the_screen_is_not_answered_ok() {
    const NO_ROOM: &str = "EBUSY:too many images in one piece of output";
    let mut terminal = TestTerminal::new(8, 4);
    terminal.feed(kitty_png("a=t,f=100,i=1,q=2", 10, 20));

    // The line feeds of four are all that one piece of output may have.
    terminal.feed("\x1b_Ga=p,i=1,c=1,r=1024\x1b\\".repeat(6));
    let mut expected = vec!["\x1b_Gi=1;OK\x1b\\".to_string(); 4];
    expected.extend(vec![format!("\x1b_Gi=1;{NO_ROOM}\x1b\\"); 2]);
    assert_eq!(terminal.take_replies(), expected);

    // Sent and shown at once: the program is told that it was not shown, and
    // the image is there to be shown later.
    terminal.feed(format!(
        "{}{}",
        "\x1b_Ga=p,i=1,c=1,r=1024,q=2\x1b\\".repeat(4),
        kitty_png("a=T,f=100,i=2,c=1,r=9", 10, 20)
    ));
    assert_eq!(
        terminal.take_replies(),
        [format!("\x1b_Gi=2;{NO_ROOM}\x1b\\")]
    );
    terminal.feed("\x1b_Ga=p,i=2\x1b\\");
    assert_eq!(terminal.take_replies(), ["\x1b_Gi=2;OK\x1b\\"]);

    // Out of anchors.
    let mut output = Vec::new();
    for _ in 0..ANCHOR_COUNT {
        terminal
            .filter
            .filter(b"\x1b_Ga=p,i=1,q=2\x1b\\", &mut output);
    }
    terminal.filter.filter(b"\x1b_Ga=p,i=1\x1b\\", &mut output);
    assert_eq!(
        terminal.take_replies(),
        [format!("\x1b_Gi=1;{NO_ROOM}\x1b\\")]
    );
}

/// A lossy, a lossless and an animated WebP file, each of one flat picture.
fn webp_files() -> [(&'static str, Vec<u8>); 3] {
    let chunk = |name: &[u8; 4], payload: &[u8]| {
        [name, &(payload.len() as u32).to_le_bytes()[..], payload].concat()
    };
    let file = |chunks: &[u8]| {
        let length = chunks.len() as u32 + 4;
        [b"RIFF", &length.to_le_bytes()[..], b"WEBP", chunks].concat()
    };
    // A key frame of 16 by 16 pixels. Every choice in it is the one a zero
    // stands for, so what follows its header is zeros.
    let mut frame = vec![0x10, 0x20, 0x00, 0x9d, 0x01, 0x2a, 16, 0, 16, 0];
    frame.resize(frame.len() + 512, 0);
    let lossy = chunk(b"VP8 ", &frame);

    let mut lossless = Vec::new();
    image::RgbaImage::from_pixel(16, 16, image::Rgba([10, 20, 30, 40]))
        .write_to(
            &mut std::io::Cursor::new(&mut lossless),
            image::ImageFormat::WebP,
        )
        .expect("encode");

    let size = [15, 0, 0, 15, 0, 0];
    let animated = [
        chunk(b"VP8X", &[&[0x02, 0, 0, 0][..], &size].concat()),
        chunk(b"ANIM", &[0; 6]),
        chunk(
            b"ANMF",
            &[&[0; 6][..], &size, &[0; 4], lossy.as_slice()].concat(),
        ),
    ]
    .concat();
    [
        ("lossy", file(&lossy)),
        ("lossless", lossless),
        ("animated", file(&animated)),
    ]
}

/// Feeds the sequence each WebP file is sent in, and checks that the still
/// pictures are drawn, that nothing comes of the animation, and that the text
/// after any of them does.
fn assert_still_webp_is_drawn(
    sequence: impl Fn(&[u8]) -> String,
    drawn: &[&str],
    refused: &[&str],
) {
    for (kind, file) in webp_files() {
        assert_eq!(
            image::guess_format(&file).ok(),
            Some(image::ImageFormat::WebP),
            "{kind}"
        );
        let mut terminal = TestTerminal::new(8, 3);
        terminal.feed(format!("{}text", sequence(&file)));
        let (images, replies) = if kind == "animated" {
            (0, refused)
        } else {
            (1, drawn)
        };
        assert_eq!(terminal.images.state.lock().images.len(), images, "{kind}");
        assert!(terminal.text(0).ends_with("text"), "{kind}");
        assert_eq!(terminal.take_replies(), replies, "{kind}");
    }
}

#[test]
fn a_still_webp_sent_as_an_iterm_file_is_drawn() {
    assert_still_webp_is_drawn(
        |file| format!("\x1b]1337;File=inline=1:{}\x07", base64(file)),
        &[],
        &[],
    );
}

#[test]
fn a_still_webp_sent_as_a_kitty_file_is_drawn() {
    assert_still_webp_is_drawn(
        |file| format!("\x1b_Ga=T,f=100,i=1;{}\x1b\\", base64(file)),
        &["\x1b_Gi=1;OK\x1b\\"],
        &["\x1b_Gi=1;EBADPNG:the image cannot be decoded\x1b\\"],
    );
}

#[test]
fn a_still_webp_sent_as_a_compressed_kitty_file_is_drawn() {
    assert_still_webp_is_drawn(
        |file| {
            use std::io::Write as _;
            let mut encoder =
                flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
            encoder.write_all(file).expect("compress");
            let compressed = encoder.finish().expect("compress");
            format!("\x1b_Ga=T,f=100,o=z,i=1;{}\x1b\\", base64(&compressed))
        },
        &["\x1b_Gi=1;OK\x1b\\"],
        &["\x1b_Gi=1;EBADPNG:the image cannot be decoded\x1b\\"],
    );
}

#[test]
fn deleting_images_has_a_share_of_time_of_its_own_and_stops_with_it() {
    let mut terminal = TestTerminal::new(8, 4);
    for id in 1..=200 {
        terminal.feed(kitty_png(&format!("a=t,f=100,i={id},q=2"), 1, 1));
    }
    terminal.filter.placer.decode_budget.spent = Duration::ZERO;
    terminal.feed("\x1b_Ga=p,i=1,q=2\x1b\\");
    let shown = terminal.image_cell(0, 0).expect("an image cell").placement;

    let budget = &mut terminal.filter.placer.delete_budget;
    budget.window_start = Instant::now();
    budget.spent = DECODE_TIME_PER_WINDOW;
    let mut output = Vec::new();
    terminal
        .filter
        .filter(b"\x1b_Ga=d,d=A\x1b\\text", &mut output);
    assert!(terminal.images.placement(shown).is_some());
    assert_eq!(terminal.images.state.lock().images.len(), 200);
    assert!(output.ends_with(b"text"));

    // An image that was slow to decode is still taken away when asked.
    terminal.filter.placer.delete_budget.spent = Duration::ZERO;
    let budget = &mut terminal.filter.placer.decode_budget;
    budget.window_start = Instant::now();
    budget.spent = DECODE_TIME_PER_WINDOW;
    terminal.feed("\x1b_Ga=d\x1b\\");
    assert!(terminal.images.placement(shown).is_none());
    assert!(terminal.filter.placer.delete_budget.spent > Duration::ZERO);
}

#[test]
fn a_kitty_transfer_left_unfinished_is_dropped_when_the_program_ends() {
    let data = base64(&png(10, 20, [1, 2, 3, 255]));
    let (first, last) = data.split_at(8);
    let begun = format!("\x1b_Ga=T,f=100,i=2,m=1;{first}\x1b\\");
    let ended = format!("\x1b_Gm=0;{last}\x1b\\");

    let mut terminal = TestTerminal::new(8, 4);
    terminal.feed(&begun);
    terminal.filter.program_ended();
    terminal.feed(&ended);
    assert!(terminal.images.state.lock().images.is_empty());
    assert_eq!(terminal.image_cell_count(), 0);
    assert!(terminal.take_replies().is_empty());

    // One that was over before the program was is there to stay.
    let mut terminal = TestTerminal::new(8, 4);
    terminal.feed(format!("{begun}{ended}"));
    terminal.filter.program_ended();
    assert_eq!(terminal.image_row(0), "00 .. .. .. .. .. .. ..");
    assert_eq!(terminal.images.state.lock().images.len(), 1);
}

#[test]
fn a_kitty_transfer_left_unfinished_is_dropped_when_pictures_go_off() {
    let data = base64(&png(10, 20, [1, 2, 3, 255]));
    let (first, last) = data.split_at(8);
    let mut terminal = TestTerminal::new(8, 4);
    terminal.feed(format!("\x1b_Ga=T,f=100,i=2,m=1;{first}\x1b\\"));
    terminal.images.set_enabled(false);
    terminal.feed("text");
    terminal.images.set_enabled(true);
    terminal.feed(format!("\x1b_Gm=0;{last}\x1b\\"));
    assert!(terminal.images.state.lock().images.is_empty());
    assert_eq!(terminal.image_cell_count(), 0);
}

#[test]
fn a_kitty_transfer_left_unfinished_is_dropped_by_a_reset() {
    let data = base64(&png(10, 20, [1, 2, 3, 255]));
    let (first, last) = data.split_at(8);
    let begun = format!("\x1b_Ga=T,f=100,i=2,m=1;{first}\x1b\\");
    let ended = format!("\x1b_Gm=0;{last}\x1b\\");

    for chunks in [
        vec![begun.clone(), "\x1bc".to_string(), ended.clone()],
        vec![format!("{begun}\x1bc{ended}")],
    ] {
        let mut terminal = TestTerminal::new(8, 4);
        for chunk in &chunks {
            terminal.feed(chunk);
        }
        assert!(terminal.images.state.lock().images.is_empty(), "{chunks:?}");
        assert_eq!(terminal.image_cell_count(), 0, "{chunks:?}");
        assert!(terminal.take_replies().is_empty(), "{chunks:?}");
    }

    // One that was over before the reset is cleared off the screen with the
    // text, and can still be shown by its name.
    let mut terminal = TestTerminal::new(8, 4);
    terminal.feed(format!("{begun}{ended}"));
    terminal.feed("\x1bc");
    assert_eq!(terminal.image_cell_count(), 0);
    assert_eq!(terminal.images.state.lock().images.len(), 1);
    terminal.feed("\x1b_Ga=p,i=2,q=1\x1b\\");
    assert_eq!(terminal.image_row(0), "00 .. .. .. .. .. .. ..");
}

/// Cells in the largest picture a screen of 512 by 64 can be given.
const SCREENFUL: usize = 512 * 64;

#[test]
fn placements_fill_only_so_many_cells_in_one_chunk_of_output() {
    let mut terminal = TestTerminal::new(512, 64);
    terminal.feed(kitty_png("a=t,f=100,i=1,q=2", 10, 20));

    // One below the other, so that each cell is filled once.
    let show = "\x1b_Ga=p,i=1,c=512,r=64\x1b\\\r\n";
    terminal.feed(format!("{}{}", show.repeat(40), iterm_file(10, 20)));

    assert_eq!(terminal.image_cell_count(), 32 * SCREENFUL);
    let mut expected = vec!["\x1b_Gi=1;OK\x1b\\".to_string(); 32];
    expected.extend(vec![
        "\x1b_Gi=1;EBUSY:too many images in one piece of output\x1b\\"
            .to_string();
        8
    ]);
    assert_eq!(terminal.take_replies(), expected);
    // The one with no name that came after could never be shown later.
    assert_eq!(terminal.images.state.lock().images.len(), 1);

    // The next chunk has a share of its own.
    terminal.feed(show);
    assert_eq!(terminal.take_replies(), ["\x1b_Gi=1;OK\x1b\\"]);
    assert_eq!(terminal.image_cell_count(), 33 * SCREENFUL);
}

#[test]
fn placements_that_leave_the_cursor_where_it_is_are_counted_as_the_screen_they_fill() {
    let mut terminal = TestTerminal::new(512, 64);
    terminal.feed(kitty_png("a=t,f=100,i=1,q=2", 10, 20));

    // Far larger than the screen, each a cell to the right of the last.
    terminal.feed("\x1b_Ga=p,i=1,c=4095,r=1024,C=1\x1b\\\x1b[C".repeat(40));

    let replies = terminal.take_replies();
    let shown = replies.iter().filter(|reply| reply.ends_with(";OK\x1b\\"));
    assert_eq!((shown.count(), replies.len()), (32, 40));
}

#[test]
fn an_image_that_leaves_the_cursor_where_it_is_fills_no_more_rows_than_the_screen_has() {
    let mut terminal = TestTerminal::new(8, 4);
    terminal.feed(kitty_png("a=t,f=100,i=1,q=2", 10, 20));
    terminal.feed(format!(
        "\x1b_Ga=p,i=1,c=2,r=10,C=1,q=2\x1b\\{}",
        "\r\n".repeat(10)
    ));
    assert_eq!(terminal.image_cell_count(), 2 * 4);
}

#[test]
fn a_placement_taken_away_before_it_is_drawn_leaves_the_cells_as_they_were() {
    let mut terminal = TestTerminal::new(8, 4);
    terminal.feed(kitty_png("a=t,f=100,i=1,q=2", 10, 20));
    terminal.feed("\x1b[2;1Hwxyz\x1b[H");
    terminal.feed("\x1b_Ga=p,i=1,c=4,r=2,C=1,q=2\x1b\\\x1b_Ga=d\x1b\\");

    assert_eq!(terminal.image_cell_count(), 0);
    assert_eq!(terminal.text(0), "");
    assert_eq!(terminal.text(1), "wxyz");
}

#[test]
fn a_placement_pushed_out_by_later_ones_of_its_image_is_not_drawn() {
    let mut terminal = TestTerminal::new(300, 2);
    terminal.feed(kitty_png("a=t,f=100,i=1,q=2", 10, 20));
    terminal.feed("\x1b_Ga=p,i=1,C=1,q=2\x1b\\\x1b[C".repeat(MAX_PLACEMENTS_PER_IMAGE + 1));

    assert_eq!(terminal.image_cell(0, 0), None);
    assert_eq!(terminal.text(0), "");
    assert!(terminal.image_cell(0, 1).is_some());
    assert_eq!(terminal.image_cell_count(), MAX_PLACEMENTS_PER_IMAGE);
}
