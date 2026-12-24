//! Decodes a Sixel string: bands of six pixel rows, one character a column.

use super::image_decoding::{DecodedImage, MAX_IMAGE_PIXELS, MAX_IMAGE_SIDE};

const COLOR_REGISTERS: usize = 1024;
const BAND_ROWS: usize = 6;
/// The most numbers any command takes: a colour's register, system and three
/// parts.
const MAX_NUMBERS: usize = 5;
/// How many times over a picture's pixels may be painted. An encoder paints
/// each once, or twice when it fills the background first; a string that
/// paints the same band without end is not a picture.
const MAX_OVERDRAW: u64 = 8;
/// What a picture too small for `MAX_OVERDRAW` to mean much may paint.
const MIN_PAINT_BUDGET: u64 = 1 << 16;

/// How many times larger than what is drawn a picture may be declared. A
/// picture that is blank at the bottom may be left unfinished there; one that
/// draws next to nothing is not worth the memory it asks for.
const MAX_DECLARED_OVER_DRAWN: u64 = 4;
/// The pixels any picture may declare, however little of it is drawn.
const MIN_DECLARED_PIXELS: u64 = 1 << 16;

/// The VT340's sixteen colours, in percent of red, green and blue.
const DEFAULT_COLORS: [[u8; 3]; 16] = [
    [0, 0, 0],
    [20, 20, 80],
    [80, 13, 13],
    [20, 80, 20],
    [80, 20, 80],
    [20, 80, 80],
    [80, 80, 20],
    [53, 53, 53],
    [26, 26, 26],
    [33, 33, 60],
    [60, 26, 26],
    [33, 60, 33],
    [60, 33, 60],
    [33, 60, 60],
    [60, 60, 33],
    [80, 80, 80],
];

fn rgb(red: u32, green: u32, blue: u32) -> [u8; 4] {
    [
        red.min(255) as u8,
        green.min(255) as u8,
        blue.min(255) as u8,
        u8::MAX,
    ]
}

/// Red, green and blue in percent.
fn rgb_percent(red: u32, green: u32, blue: u32) -> [u8; 4] {
    let byte = |percent: u32| (percent.min(100) * 255 + 50) / 100;
    rgb(byte(red), byte(green), byte(blue))
}

/// Hue in degrees with blue at 0, as Sixel has it; lightness and saturation
/// in percent.
fn hls(hue: u32, lightness: u32, saturation: u32) -> [u8; 4] {
    let hue = ((hue % 360 + 240) % 360) as f32 / 360.0;
    let lightness = lightness.min(100) as f32 / 100.0;
    let saturation = saturation.min(100) as f32 / 100.0;
    let upper = if lightness <= 0.5 {
        lightness * (1.0 + saturation)
    } else {
        lightness + saturation - lightness * saturation
    };
    let lower = 2.0 * lightness - upper;
    let channel = |offset: f32| {
        let hue = (hue + offset).rem_euclid(1.0);
        let value = if hue < 1.0 / 6.0 {
            lower + (upper - lower) * 6.0 * hue
        } else if hue < 0.5 {
            upper
        } else if hue < 2.0 / 3.0 {
            lower + (upper - lower) * (2.0 / 3.0 - hue) * 6.0
        } else {
            lower
        };
        (value * 255.0).round() as u32
    };
    rgb(channel(1.0 / 3.0), channel(0.0), channel(-1.0 / 3.0))
}

/// Reads the numbers of `1;2;3` from `data[*position..]`, leaving `position`
/// at the first byte that is not part of them. Those past `MAX_NUMBERS` are
/// skipped.
fn numbers(data: &[u8], position: &mut usize) -> Vec<u32> {
    let mut numbers = Vec::with_capacity(MAX_NUMBERS);
    let mut current: Option<u32> = None;
    while let Some(&byte) = data.get(*position) {
        match byte {
            b'0'..=b'9' => {
                let digit = u32::from(byte - b'0');
                current = Some(
                    current
                        .unwrap_or(0)
                        .saturating_mul(10)
                        .saturating_add(digit),
                );
            }
            b';' => {
                let number = current.take().unwrap_or(0);
                if numbers.len() < MAX_NUMBERS {
                    numbers.push(number);
                }
            }
            _ => break,
        }
        *position += 1;
    }
    if let Some(current) = current
        && numbers.len() < MAX_NUMBERS
    {
        numbers.push(current);
    }
    numbers
}

/// The same sixel, six pixels top to bottom, in `count` columns from `column`.
struct Run {
    column: usize,
    band_row: usize,
    sixel: u8,
    count: usize,
    color: [u8; 4],
}

enum Event {
    /// The size the string says the picture has.
    Declared {
        width: usize,
        height: usize,
    },
    Run(Run),
}

/// Reads `data` from the start, handing over what it holds until `on_event`
/// answers false. False when it did, or a run reaches past any picture.
fn read(data: &[u8], mut on_event: impl FnMut(Event) -> bool) -> bool {
    let mut palette = vec![rgb(0, 0, 0); COLOR_REGISTERS];
    for (register, [red, green, blue]) in DEFAULT_COLORS.into_iter().enumerate() {
        palette[register] = rgb_percent(red.into(), green.into(), blue.into());
    }
    let mut color = palette[0];
    let mut column = 0usize;
    let mut band_row = 0usize;
    let mut repeat = 1usize;
    let mut position = 0;

    while let Some(&byte) = data.get(position) {
        position += 1;
        match byte {
            b'"' => {
                let attributes = numbers(data, &mut position);
                if let (Some(&width), Some(&height)) = (attributes.get(2), attributes.get(3))
                    && width > 0
                    && height > 0
                    && !on_event(Event::Declared {
                        width: width as usize,
                        height: height as usize,
                    })
                {
                    return false;
                }
            }
            b'#' => {
                let arguments = numbers(data, &mut position);
                let Some(&register) = arguments.first() else {
                    continue;
                };
                let register = register as usize % COLOR_REGISTERS;
                if let [_, system, first, second, third, ..] = arguments[..] {
                    palette[register] = match system {
                        1 => hls(first, second, third),
                        _ => rgb_percent(first, second, third),
                    };
                }
                color = palette[register];
            }
            b'!' => {
                repeat = numbers(data, &mut position)
                    .first()
                    .copied()
                    .unwrap_or(1)
                    .max(1) as usize;
            }
            b'$' => column = 0,
            b'-' => {
                column = 0;
                band_row = band_row.saturating_add(BAND_ROWS);
            }
            b'?'..=b'~' => {
                let run = Run {
                    column,
                    band_row,
                    sixel: byte - b'?',
                    count: repeat,
                    color,
                };
                let Some(next_column) = column.checked_add(repeat) else {
                    return false;
                };
                if !on_event(Event::Run(run)) {
                    return false;
                }
                column = next_column;
                repeat = 1;
            }
            _ => {}
        }
    }
    true
}

/// The size of the picture `data` draws, which is the size it declares unless
/// that is far larger than what is drawn. `None` when it draws nothing, is
/// larger than a picture may be, or paints far more than it has pixels.
fn measure(data: &[u8]) -> Option<(usize, usize)> {
    let longest_side = MAX_IMAGE_SIDE as usize;
    let mut declared = None;
    let mut drawn_width = 0usize;
    let mut drawn_height = 0usize;
    let mut painted = 0u64;
    let read_to_the_end = read(data, |event| {
        match event {
            Event::Declared { width, height } => {
                if width > longest_side || height > longest_side {
                    return false;
                }
                declared = Some((width, height));
            }
            Event::Run(run) => {
                let right = run.column.saturating_add(run.count);
                let bottom = run.band_row.saturating_add(BAND_ROWS);
                // The last band may reach past the longest side when the
                // declared height cuts it short.
                if right > longest_side || bottom > longest_side.next_multiple_of(BAND_ROWS) {
                    return false;
                }
                drawn_width = drawn_width.max(right);
                drawn_height = drawn_height.max(bottom);
                painted += run.count as u64 * u64::from(run.sixel.count_ones());
            }
        }
        true
    });
    if !read_to_the_end || drawn_width == 0 {
        return None;
    }

    // The last band is padded to six rows; the declared height says where
    // the picture really ends.
    let (width, height) = match declared {
        Some((width, height)) => (
            width.max(drawn_width),
            if drawn_height <= height.next_multiple_of(BAND_ROWS) {
                height
            } else {
                drawn_height
            },
        ),
        None => (drawn_width, drawn_height),
    };
    let pixels = width as u64 * height as u64;
    if height > longest_side || pixels > MAX_IMAGE_PIXELS {
        return None;
    }
    let drawn = drawn_width as u64 * drawn_height as u64;
    let (width, height, pixels) =
        if pixels > (drawn * MAX_DECLARED_OVER_DRAWN).max(MIN_DECLARED_PIXELS) {
            let height = height.min(drawn_height);
            (drawn_width, height, drawn_width as u64 * height as u64)
        } else {
            (width, height, pixels)
        };
    let affordable = painted <= (pixels * MAX_OVERDRAW).max(MIN_PAINT_BUDGET);
    affordable.then_some((width, height))
}

/// `None` when nothing is drawn, or the picture is refused for its size.
pub fn decode_sixel(data: &[u8]) -> Option<DecodedImage> {
    // Measured first, so that the pixels are allocated once and a string
    // that would be refused costs no more than reading it.
    let (width, height) = measure(data)?;
    let mut rgba = vec![0; width * height * 4];
    read(data, |event| {
        let Event::Run(run) = event else {
            return true;
        };
        for bit in 0..BAND_ROWS {
            let row = run.band_row + bit;
            if run.sixel & (1 << bit) == 0 || row >= height {
                continue;
            }
            let start = (row * width + run.column) * 4;
            if let Some(pixels) = rgba.get_mut(start..start + run.count * 4) {
                for pixel in pixels.chunks_exact_mut(4) {
                    pixel.copy_from_slice(&run.color);
                }
            }
        }
        true
    });
    DecodedImage::from_rgba(width as u32, height as u32, rgba)
}

#[cfg(test)]
mod tests {
    use super::*;

    const RED: [u8; 4] = [255, 0, 0, 255];
    const BLUE: [u8; 4] = [0, 0, 255, 255];
    const CLEAR: [u8; 4] = [0, 0, 0, 0];

    fn pixel(image: &DecodedImage, column: u32, row: u32) -> [u8; 4] {
        let start = ((row * image.width + column) * 4) as usize;
        image.rgba[start..start + 4].try_into().expect("four bytes")
    }

    #[test]
    fn only_the_numbers_a_command_can_use_are_kept() {
        let mut position = 0;
        assert_eq!(numbers(b"1;;3;4;5;6;7~", &mut position), [1, 0, 3, 4, 5]);
        assert_eq!(position, 12);

        let long = [&b";".repeat(100_000)[..], b"9#"].concat();
        let mut position = 0;
        assert_eq!(numbers(&long, &mut position), [0; 5]);
        assert_eq!(position, 100_001);
    }

    #[test]
    fn a_hue_however_large_is_an_angle() {
        let red = hls(120, 50, 100);
        assert_eq!(red, RED);
        assert_eq!(hls(120 + 360, 50, 100), red);
        // 4294967295 degrees are 255 past the last full turn.
        assert_eq!(hls(u32::MAX, 50, 100), hls(255, 50, 100));
        let image = decode_sixel(b"#1;1;4294967295;50;100~").expect("a picture");
        assert_eq!(pixel(&image, 0, 0), hls(255, 50, 100));
    }

    #[test]
    fn each_character_draws_six_pixels_top_bit_first() {
        // `@` is 1: the top pixel only. `~` is 63: all six. `A` is 2.
        let image = decode_sixel(b"#1;2;100;0;0#1@~A").expect("decoded");
        assert_eq!((image.width, image.height), (3, 6));
        assert_eq!(pixel(&image, 0, 0), RED);
        assert_eq!(pixel(&image, 0, 1), CLEAR);
        for row in 0..6 {
            assert_eq!(pixel(&image, 1, row), RED);
        }
        assert_eq!(pixel(&image, 2, 0), CLEAR);
        assert_eq!(pixel(&image, 2, 1), RED);
        assert_eq!(pixel(&image, 2, 2), CLEAR);
    }

    #[test]
    fn repeats_returns_and_new_bands_move_the_pen() {
        // Three red columns, back to the start, one blue column over the
        // first, then a second band with one red pixel at its top left.
        let image = decode_sixel(b"#1;2;100;0;0#2;2;0;0;100#1!3~$#2~-#1@").expect("decoded");
        assert_eq!((image.width, image.height), (3, 12));
        assert_eq!(pixel(&image, 0, 0), BLUE);
        assert_eq!(pixel(&image, 1, 5), RED);
        assert_eq!(pixel(&image, 2, 5), RED);
        assert_eq!(pixel(&image, 0, 6), RED);
        assert_eq!(pixel(&image, 0, 7), CLEAR);
        assert_eq!(pixel(&image, 1, 6), CLEAR);
    }

    #[test]
    fn the_declared_size_cuts_the_padding_of_the_last_band() {
        let image = decode_sixel(b"\"1;1;2;4#1;2;100;0;0#1~~").expect("decoded");
        assert_eq!((image.width, image.height), (2, 4));

        // Declared larger than what is drawn: the rest stays clear.
        let image = decode_sixel(b"\"1;1;4;12#1;2;100;0;0#1~").expect("decoded");
        assert_eq!((image.width, image.height), (4, 12));
        assert_eq!(pixel(&image, 0, 0), RED);
        assert_eq!(pixel(&image, 3, 11), CLEAR);

        // Declared smaller than what is drawn: what is drawn wins.
        let image = decode_sixel(b"\"1;1;1;1#1;2;100;0;0#1~~-~").expect("decoded");
        assert_eq!((image.width, image.height), (2, 12));
    }

    #[test]
    fn a_declared_size_far_past_what_is_drawn_is_cut_to_what_is_drawn() {
        let size = |data: &[u8]| {
            let image = decode_sixel(data).expect("decoded");
            (image.width, image.height)
        };
        // Twenty bytes must not be given the memory of eight million pixels.
        assert_eq!(size(b"\"1;1;4000;2000~"), (1, 6));
        assert_eq!(size(b"\"1;1;8000;4~"), (8000, 4));
        assert_eq!(size(b"\"1;1;8192;9~"), (1, 6));

        // A picture that is blank at the bottom keeps its size.
        let drawn = |bands: usize| {
            let bands = vec!["!800~"; bands].join("-");
            size(format!("\"1;1;800;600{bands}").as_bytes())
        };
        assert_eq!(drawn(25), (800, 600));
        assert_eq!(drawn(24), (800, 144));
    }

    #[test]
    fn colours_come_from_the_default_registers_until_they_are_defined() {
        // Register 0 is black, register 2 the VT340's red.
        let image = decode_sixel(b"~#2~").expect("decoded");
        assert_eq!(pixel(&image, 0, 0), [0, 0, 0, 255]);
        assert_eq!(pixel(&image, 1, 0), [204, 33, 33, 255]);

        // A register past the last one wraps instead of being dropped.
        let image = decode_sixel(b"#1025;2;0;0;100#1~").expect("decoded");
        assert_eq!(pixel(&image, 0, 0), BLUE);
    }

    #[test]
    fn hue_lightness_saturation_colours_have_blue_at_zero_degrees() {
        let image = decode_sixel(b"#1;1;0;50;100~#2;1;120;50;100~#3;1;240;50;100~#4;1;0;100;0~")
            .expect("decoded");
        assert_eq!(pixel(&image, 0, 0), BLUE);
        assert_eq!(pixel(&image, 1, 0), RED);
        assert_eq!(pixel(&image, 2, 0), [0, 255, 0, 255]);
        assert_eq!(pixel(&image, 3, 0), [255, 255, 255, 255]);
    }

    #[test]
    fn bytes_that_are_not_sixel_are_skipped() {
        let image = decode_sixel(b"\r\n#1;2;100;0;0\x07#1 ~\n").expect("decoded");
        assert_eq!((image.width, image.height), (1, 6));
        assert_eq!(pixel(&image, 0, 0), RED);
    }

    #[test]
    fn a_string_that_draws_nothing_is_no_image() {
        assert_eq!(decode_sixel(b""), None);
        assert_eq!(decode_sixel(b"#1;2;100;0;0$-"), None);
        assert_eq!(decode_sixel(b"\"1;1;10;10"), None);
    }

    #[test]
    fn a_picture_past_the_pixel_limit_is_refused() {
        // 4000 columns of 2004 rows is past the limit; of 1998 rows it is not.
        let bands = |count: usize| vec!["!4000~"; count].join("-");
        assert_eq!(decode_sixel(bands(334).as_bytes()), None);
        let image = decode_sixel(bands(333).as_bytes()).expect("decoded");
        assert_eq!((image.width, image.height), (4000, 1998));

        assert_eq!(decode_sixel(b"\"1;1;4000;2001~"), None);
        assert_eq!(decode_sixel(b"!4294967295~!4294967295~"), None);
        assert_eq!(decode_sixel(b"\"1;1;4294967295;4294967295~"), None);
    }

    #[test]
    fn a_picture_longer_than_a_texture_can_be_is_refused() {
        // Few pixels, but no graphics card takes a texture this long.
        assert_eq!(decode_sixel(b"!8193~"), None);
        let image = decode_sixel(b"!8192~").expect("decoded");
        assert_eq!((image.width, image.height), (8192, 6));

        let bands = |count: usize| vec!["~"; count].join("-");
        assert_eq!(decode_sixel(bands(1366).as_bytes()), None);
        let image = decode_sixel(bands(1365).as_bytes()).expect("decoded");
        assert_eq!((image.width, image.height), (1, 8190));
    }

    #[test]
    fn a_picture_that_grows_downwards_at_the_pixel_limit_is_refused_not_a_crash() {
        // Wide first, then band after band until it is past the limit, then
        // one more column in the last band.
        let mut data = b"!4000~".to_vec();
        data.extend(std::iter::repeat_n(b'-', 334));
        data.push(b'~');
        assert_eq!(decode_sixel(&data), None);

        // Drawn a column at a time and never declared, to well within the
        // limit: 1100 columns by 3912 rows.
        let band = "~".repeat(1100);
        let data = vec![band.as_str(); 652].join("-");
        let image = decode_sixel(data.as_bytes()).expect("decoded");
        assert_eq!((image.width, image.height), (1100, 3912));
        assert_eq!(pixel(&image, 1099, 3911), [0, 0, 0, 255]);
    }

    #[test]
    fn drawing_over_the_same_pixels_without_end_is_given_up_on() {
        // One band, drawn over forty times: far more work than its pixels.
        let mut data = Vec::new();
        for _ in 0..40 {
            data.extend_from_slice(b"!8000~$");
        }
        assert_eq!(decode_sixel(&data), None);

        // A handful of colours over one band is what pictures do.
        let mut data = Vec::new();
        for register in 1..=4 {
            data.extend_from_slice(format!("#{register}!8000~$").as_bytes());
        }
        assert!(decode_sixel(&data).is_some());
    }

    #[test]
    fn columns_left_blank_and_a_second_band_are_part_of_the_picture() {
        // One column, nine left blank, one more, then a second band.
        let image = decode_sixel(b"#1;2;100;0;0#1~!9?~-~").expect("decoded");
        assert_eq!((image.width, image.height), (11, 12));
        assert_eq!(pixel(&image, 0, 0), RED);
        assert_eq!(pixel(&image, 5, 0), CLEAR);
        assert_eq!(pixel(&image, 10, 5), RED);
        assert_eq!(pixel(&image, 0, 11), RED);
    }
}
