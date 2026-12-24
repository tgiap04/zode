//! Turns the payload of an image escape sequence into pixels and a size in
//! cells.

use std::io::{Cursor, Read as _};
use std::panic::{UnwindSafe, catch_unwind};

use base64::Engine as _;
use base64::engine::general_purpose::GeneralPurpose;
use base64::engine::{DecodePaddingMode, GeneralPurposeConfig};
use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader, Limits};

use super::sequence_filter::MAX_SEQUENCE_BYTES;
use super::webp_bounds::bounded_webp;

/// The only formats decoded, whatever else the decoder was built with: these
/// bytes are a program's output, and each further format is one more parser to
/// trust with it. The WebP decoder takes no limit on what it allocates, so a
/// file of that format gets to it only through `bounded_webp`.
const DECODED_FORMATS: [ImageFormat; 5] = [
    ImageFormat::Png,
    ImageFormat::Jpeg,
    ImageFormat::Gif,
    ImageFormat::Bmp,
    ImageFormat::WebP,
];
/// An image with more pixels is not decoded.
pub const MAX_IMAGE_PIXELS: u64 = 8_000_000;
/// An image wider or taller is not decoded: past some length, which differs
/// from one graphics card to the next, a picture cannot be made a texture.
pub const MAX_IMAGE_SIDE: u32 = 8192;
/// What a decoder may take besides the pixels: the rows and chunks it reads
/// into, and a colour profile. The pixels are not counted against it. They
/// take up to eight bytes each, four channels of sixteen bits, and four more
/// while those are cut down to eight bits: 96 MB for the largest image.
const MAX_DECODER_OVERHEAD_BYTES: u64 = 4 * 1024 * 1024;
/// An image asked to be drawn over more rows is drawn over this many. The
/// tallest image there may be, in lines no higher than eight pixels, has as
/// many; one that asks for more only pushes the scrollback out.
pub const MAX_IMAGE_ROWS: u32 = 1024;
/// The column of an image is kept in twelve bits of a cell.
pub const MAX_IMAGE_COLUMNS: u32 = 4095;

const BASE64: GeneralPurpose = GeneralPurpose::new(
    &base64::alphabet::STANDARD,
    GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent),
);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecodedImage {
    pub width: u32,
    pub height: u32,
    /// Four bytes a pixel: red, green, blue, alpha.
    pub rgba: Vec<u8>,
}

impl DecodedImage {
    pub fn from_rgba(width: u32, height: u32, rgba: Vec<u8>) -> Option<Self> {
        let pixels = pixel_count(width, height)?;
        (rgba.len() as u64 == pixels * 4).then_some(Self {
            width,
            height,
            rgba,
        })
    }

    pub fn from_rgb(width: u32, height: u32, rgb: &[u8]) -> Option<Self> {
        let pixels = pixel_count(width, height)?;
        if rgb.len() as u64 != pixels * 3 {
            return None;
        }
        let mut rgba = Vec::with_capacity(rgb.len() / 3 * 4);
        for pixel in rgb.chunks_exact(3) {
            rgba.extend_from_slice(pixel);
            rgba.push(u8::MAX);
        }
        Some(Self {
            width,
            height,
            rgba,
        })
    }
}

/// How many pixels an image of this size has; `None` for a size no image
/// may have.
pub fn pixel_count(width: u32, height: u32) -> Option<u64> {
    let pixels = u64::from(width) * u64::from(height);
    (pixels > 0 && pixels <= MAX_IMAGE_PIXELS && width.max(height) <= MAX_IMAGE_SIDE)
        .then_some(pixels)
}

pub fn decode_base64(text: &[u8]) -> Option<Vec<u8>> {
    if text.iter().any(u8::is_ascii_whitespace) {
        let text: Vec<u8> = text
            .iter()
            .copied()
            .filter(|byte| !byte.is_ascii_whitespace())
            .collect();
        BASE64.decode(text).ok()
    } else {
        BASE64.decode(text).ok()
    }
}

/// Decodes a file in one of `DECODED_FORMATS`, the first frame of one that has
/// several.
pub fn decode_image_file(bytes: &[u8]) -> Option<DecodedImage> {
    refused_on_panic(|| {
        let image = DynamicImage::from_decoder(image_decoder(bytes)?)
            .ok()?
            .into_rgba8();
        DecodedImage::from_rgba(image.width(), image.height(), image.into_raw())
    })
}

/// Runs a decoder, taking one that panics on its input to have refused it.
/// The panic would otherwise end the thread that reads the terminal, or the
/// app, by unwinding through the run loop that called it.
fn refused_on_panic<D>(decode: impl FnOnce() -> Option<D> + UnwindSafe) -> Option<D> {
    catch_unwind(decode).unwrap_or_else(|_| {
        log::error!("an image decoder panicked, and its image is not shown");
        None
    })
}

/// A decoder that takes no more memory than the pixels of the largest image
/// allowed and `MAX_DECODER_OVERHEAD_BYTES`, whatever sizes the file claims for
/// its parts. The WebP decoder ignores that limit, and `bounded_webp` bounds
/// instead what a file can make it take.
fn image_decoder(bytes: &[u8]) -> Option<impl ImageDecoder> {
    let format = image::guess_format(bytes).ok()?;
    if !DECODED_FORMATS.contains(&format) {
        return None;
    }
    let bytes = if format == ImageFormat::WebP {
        bounded_webp(bytes)?
    } else {
        bytes
    };
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_IMAGE_SIDE);
    limits.max_image_height = Some(MAX_IMAGE_SIDE);
    limits.max_alloc = Some(MAX_DECODER_OVERHEAD_BYTES);

    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    reader.limits(limits.clone());
    let mut decoder = reader.into_decoder().ok()?;
    let (width, height) = decoder.dimensions();
    let pixels = pixel_count(width, height)?;
    if format == ImageFormat::Gif {
        // A frame has a size of its own, which nothing holds to that of the
        // screen checked here. One that is not laid out like the screen is
        // decoded apart, and that is what counts against this limit.
        limits.max_alloc = Some(pixels * u64::from(decoder.color_type().bytes_per_pixel()));
        decoder.set_limits(limits).ok()?;
    }
    Some(decoder)
}

/// Inflates zlib data, refusing more than `max_bytes` of it.
pub fn inflate(compressed: &[u8], max_bytes: u64) -> Option<Vec<u8>> {
    let mut inflated = Vec::new();
    flate2::read::ZlibDecoder::new(compressed)
        .take(max_bytes + 1)
        .read_to_end(&mut inflated)
        .ok()?;
    (inflated.len() as u64 <= max_bytes).then_some(inflated)
}

/// The terminal's grid, in the unit image sizes are taken to be in.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CellMetrics {
    pub cell_width: f32,
    pub cell_height: f32,
    pub columns: u32,
    pub rows: u32,
}

impl CellMetrics {
    /// The size of one cell, or a usual one while the terminal has not been
    /// laid out yet.
    pub fn cell_size(&self) -> (f32, f32) {
        (
            if self.cell_width > 0.0 {
                self.cell_width
            } else {
                8.0
            },
            if self.cell_height > 0.0 {
                self.cell_height
            } else {
                16.0
            },
        )
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Dimension {
    #[default]
    Auto,
    Cells(u32),
    Pixels(u32),
    Percent(u32),
}

/// The cells an image covers and the size it is drawn at over them.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ImageExtent {
    pub columns: u32,
    pub rows: u32,
    pub width: f32,
    pub height: f32,
}

pub fn image_extent(
    image_width: u32,
    image_height: u32,
    width: Dimension,
    height: Dimension,
    preserve_aspect_ratio: bool,
    metrics: CellMetrics,
) -> ImageExtent {
    let (cell_width, cell_height) = metrics.cell_size();
    let columns = metrics.columns.clamp(1, MAX_IMAGE_COLUMNS);
    let image_width = image_width.max(1) as f32;
    let image_height = image_height.max(1) as f32;
    let resolve = |dimension: Dimension, cell: f32, cells: u32| {
        match dimension {
            Dimension::Auto => None,
            Dimension::Cells(count) => Some(count as f32 * cell),
            Dimension::Pixels(pixels) => Some(pixels as f32),
            Dimension::Percent(percent) => Some(cells as f32 * cell * percent as f32 / 100.0),
        }
        .filter(|size| *size > 0.0)
    };

    let (mut width, mut height) = match (
        resolve(width, cell_width, columns),
        resolve(height, cell_height, metrics.rows.max(1)),
    ) {
        (None, None) => (image_width, image_height),
        (Some(width), None) => (width, image_height * width / image_width),
        (None, Some(height)) => (image_width * height / image_height, height),
        (Some(width), Some(height)) if preserve_aspect_ratio => {
            let scale = (width / image_width).min(height / image_height);
            (image_width * scale, image_height * scale)
        }
        (Some(width), Some(height)) => (width, height),
    };

    let available_width = columns as f32 * cell_width;
    if width > available_width {
        height *= available_width / width;
        width = available_width;
    }
    let max_height = MAX_IMAGE_ROWS as f32 * cell_height;
    if height > max_height {
        height = max_height;
    }

    ImageExtent {
        columns: ((width / cell_width).ceil() as u32).clamp(1, columns),
        rows: ((height / cell_height).ceil() as u32).clamp(1, MAX_IMAGE_ROWS),
        width,
        height,
    }
}

/// The largest file one iTerm2 sequence can carry, four characters of it to
/// three bytes, and so the largest that may be announced in parts.
pub const MAX_FILE_BYTES: u64 = (MAX_SEQUENCE_BYTES / 4 * 3) as u64;

/// What iTerm2 says of a file besides its data.
#[derive(Debug)]
pub struct ItermArguments {
    pub inline: bool,
    pub width: Dimension,
    pub height: Dimension,
    pub preserve_aspect_ratio: bool,
    /// What the file is announced to hold.
    pub size: Option<u64>,
}

/// An inline file of iTerm2's `OSC 1337 ; File =` sequence.
#[derive(Debug, PartialEq, Eq)]
pub struct ItermFile {
    pub width: Dimension,
    pub height: Dimension,
    pub preserve_aspect_ratio: bool,
    pub image: DecodedImage,
}

/// `None` for a file that is not to be shown inline, or cannot be.
pub fn decode_iterm_file(body: &[u8]) -> Option<ItermFile> {
    let separator = body.iter().position(|byte| *byte == b':')?;
    let arguments = parse_iterm_arguments(&body[..separator])?;
    decode_iterm_data(arguments, &body[separator + 1..])
}

/// `None` when an argument is not text.
pub fn parse_iterm_arguments(arguments: &[u8]) -> Option<ItermArguments> {
    let mut parsed = ItermArguments {
        inline: false,
        width: Dimension::Auto,
        height: Dimension::Auto,
        preserve_aspect_ratio: true,
        size: None,
    };
    for argument in arguments.split(|byte| *byte == b';') {
        let Some(equals) = argument.iter().position(|byte| *byte == b'=') else {
            continue;
        };
        let value = std::str::from_utf8(&argument[equals + 1..]).ok()?.trim();
        match &argument[..equals] {
            b"inline" => parsed.inline = value == "1",
            b"width" => parsed.width = parse_iterm_dimension(value),
            b"height" => parsed.height = parse_iterm_dimension(value),
            b"preserveAspectRatio" => parsed.preserve_aspect_ratio = value != "0",
            // A size that is no number this can hold is too large for it.
            b"size" => parsed.size = Some(value.parse().unwrap_or(u64::MAX)),
            _ => {}
        }
    }
    Some(parsed)
}

/// The file `data` holds in base64, to be shown as `arguments` say.
pub fn decode_iterm_data(arguments: ItermArguments, data: &[u8]) -> Option<ItermFile> {
    if !arguments.inline {
        return None;
    }
    Some(ItermFile {
        width: arguments.width,
        height: arguments.height,
        preserve_aspect_ratio: arguments.preserve_aspect_ratio,
        image: decode_image_file(&decode_base64(data)?)?,
    })
}

fn parse_iterm_dimension(value: &str) -> Dimension {
    let parsed = if let Some(pixels) = value.strip_suffix("px") {
        pixels.parse().ok().map(Dimension::Pixels)
    } else if let Some(percent) = value.strip_suffix('%') {
        percent.parse().ok().map(Dimension::Percent)
    } else {
        value.parse().ok().map(Dimension::Cells)
    };
    parsed.unwrap_or(Dimension::Auto)
}

#[cfg(test)]
pub(crate) mod test_images {
    use super::*;

    /// A PNG file of the given size, every pixel `rgba`.
    pub fn png(width: u32, height: u32, rgba: [u8; 4]) -> Vec<u8> {
        let image = image::RgbaImage::from_pixel(width, height, image::Rgba(rgba));
        let mut bytes = Vec::new();
        image
            .write_to(&mut Cursor::new(&mut bytes), image::ImageFormat::Png)
            .expect("encode png");
        bytes
    }

    pub fn base64(bytes: &[u8]) -> String {
        base64::engine::general_purpose::STANDARD.encode(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::test_images::*;
    use super::*;

    const METRICS: CellMetrics = CellMetrics {
        cell_width: 10.0,
        cell_height: 20.0,
        columns: 80,
        rows: 24,
    };

    fn extent(
        width: u32,
        height: u32,
        wanted: (Dimension, Dimension),
        preserve: bool,
    ) -> (u32, u32, f32, f32) {
        let extent = image_extent(width, height, wanted.0, wanted.1, preserve, METRICS);
        (extent.columns, extent.rows, extent.width, extent.height)
    }

    #[test]
    fn an_image_covers_the_cells_its_pixels_reach_into() {
        let auto = (Dimension::Auto, Dimension::Auto);
        assert_eq!(extent(100, 40, auto, true), (10, 2, 100.0, 40.0));
        assert_eq!(extent(101, 41, auto, true), (11, 3, 101.0, 41.0));
        assert_eq!(extent(1, 1, auto, true), (1, 1, 1.0, 1.0));
    }

    #[test]
    fn an_image_wider_than_the_terminal_is_scaled_down_to_fit() {
        let auto = (Dimension::Auto, Dimension::Auto);
        assert_eq!(extent(800, 400, auto, true), (80, 20, 800.0, 400.0));
        assert_eq!(extent(1600, 400, auto, true), (80, 10, 800.0, 200.0));
    }

    #[test]
    fn a_requested_size_is_honoured_keeping_the_proportions_unless_told_otherwise() {
        use Dimension::*;
        assert_eq!(
            extent(100, 50, (Cells(20), Auto), true),
            (20, 5, 200.0, 100.0)
        );
        assert_eq!(extent(100, 50, (Auto, Cells(1)), true), (4, 1, 40.0, 20.0));
        assert_eq!(
            extent(100, 50, (Pixels(50), Auto), true),
            (5, 2, 50.0, 25.0)
        );
        assert_eq!(
            extent(100, 50, (Percent(50), Auto), true),
            (40, 10, 400.0, 200.0)
        );
        assert_eq!(
            extent(100, 50, (Auto, Percent(50)), true),
            (48, 12, 480.0, 240.0)
        );
        // Both given: fitted inside the box, or stretched to it.
        assert_eq!(
            extent(100, 50, (Cells(10), Cells(10)), true),
            (10, 3, 100.0, 50.0)
        );
        assert_eq!(
            extent(100, 50, (Cells(10), Cells(10)), false),
            (10, 10, 100.0, 200.0)
        );
        // A size of nothing is no size.
        assert_eq!(
            extent(100, 40, (Cells(0), Pixels(0)), true),
            (10, 2, 100.0, 40.0)
        );
    }

    #[test]
    fn an_image_taller_than_a_cell_can_count_is_cut_off() {
        let extent = image_extent(1, 200_000, Dimension::Auto, Dimension::Auto, true, METRICS);
        assert_eq!(extent.rows, MAX_IMAGE_ROWS);
        assert_eq!(extent.height, MAX_IMAGE_ROWS as f32 * 20.0);
    }

    #[test]
    fn a_terminal_that_has_no_size_yet_still_gives_a_usable_extent() {
        let metrics = CellMetrics {
            cell_width: 0.0,
            cell_height: 0.0,
            columns: 0,
            rows: 0,
        };
        let extent = image_extent(16, 16, Dimension::Auto, Dimension::Auto, true, metrics);
        assert_eq!((extent.columns, extent.rows), (1, 1));
    }

    #[test]
    fn an_inline_iterm_file_is_decoded_with_its_requested_size() {
        let body = format!(
            "name=cGl4ZWwucG5n;size=70;width=5;height=50%;preserveAspectRatio=0;inline=1:{}",
            base64(&png(3, 2, [10, 20, 30, 255]))
        );
        let file = decode_iterm_file(body.as_bytes()).expect("decoded");
        assert_eq!(file.width, Dimension::Cells(5));
        assert_eq!(file.height, Dimension::Percent(50));
        assert!(!file.preserve_aspect_ratio);
        assert_eq!((file.image.width, file.image.height), (3, 2));
        assert_eq!(file.image.rgba, [10, 20, 30, 255].repeat(6));

        let body = format!(
            "inline=1;width=120px;height=auto:{}",
            base64(&png(1, 1, [0; 4]))
        );
        let file = decode_iterm_file(body.as_bytes()).expect("decoded");
        assert_eq!(file.width, Dimension::Pixels(120));
        assert_eq!(file.height, Dimension::Auto);
        assert!(file.preserve_aspect_ratio);
    }

    #[test]
    fn an_iterm_file_that_is_a_download_or_not_an_image_is_refused() {
        let image = base64(&png(1, 1, [0; 4]));
        assert_eq!(
            decode_iterm_file(format!("inline=0:{image}").as_bytes()),
            None
        );
        assert_eq!(
            decode_iterm_file(format!("name=eA==:{image}").as_bytes()),
            None
        );
        assert_eq!(
            decode_iterm_file(format!("inline=1{image}").as_bytes()),
            None
        );
        assert_eq!(decode_iterm_file(b"inline=1:not base64!"), None);
        assert_eq!(decode_iterm_file(b"inline=1:aGVsbG8="), None);
        assert_eq!(decode_iterm_file(b"inline=1:"), None);
    }

    #[test]
    fn base64_is_read_with_or_without_padding_and_line_breaks() {
        assert_eq!(decode_base64(b"aGVsbG8="), Some(b"hello".to_vec()));
        assert_eq!(decode_base64(b"aGVsbG8"), Some(b"hello".to_vec()));
        assert_eq!(decode_base64(b"aGVs\r\nbG8=\n"), Some(b"hello".to_vec()));
        assert_eq!(decode_base64(b"a"), None);
    }

    #[test]
    fn an_image_file_past_the_pixel_limit_is_not_decoded() {
        // 4000 x 2001 is one row over the limit; a file that small compresses
        // to a few kilobytes, so the limit is what refuses it.
        let over = png(4000, 2001, [0, 0, 0, 255]);
        assert_eq!(decode_image_file(&over), None);
        let at = png(4000, 2000, [0, 0, 0, 255]);
        assert_eq!(decode_image_file(&at).map(|image| image.width), Some(4000));
    }

    #[test]
    fn a_format_outside_the_list_is_refused_even_when_the_decoder_knows_it() {
        // A one-pixel QOI file: its header, one RGBA pixel, the end marker.
        let mut qoi = b"qoif".to_vec();
        qoi.extend_from_slice(&[0, 0, 0, 1, 0, 0, 0, 1, 4, 0]);
        qoi.extend_from_slice(&[0xff, 10, 20, 30, 255]);
        qoi.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0, 1]);
        assert_eq!(image::guess_format(&qoi).ok(), Some(ImageFormat::Qoi));
        assert_eq!(decode_image_file(&qoi), None);
    }

    #[test]
    fn a_webp_file_is_decoded() {
        use crate::terminal_images::webp_bounds::test_files;

        let lossless = decode_image_file(&test_files::encoded(17, 5)).expect("lossless");
        assert_eq!((lossless.width, lossless.height), (17, 5));
        assert_eq!(lossless.rgba[4..8], [1, 0, 30, 41]);

        let lossy = test_files::riff(&test_files::chunk(
            b"VP8 ",
            &test_files::lossy_frame(16, 16),
        ));
        let lossy = decode_image_file(&lossy).expect("lossy");
        assert_eq!((lossy.width, lossy.height), (16, 16));

        let see_through = test_files::riff(
            &[
                test_files::extended_header(0x10, 16, 16),
                test_files::chunk(b"ALPH", &[&[0][..], &[128; 256]].concat()),
                test_files::chunk(b"VP8 ", &test_files::lossy_frame(16, 16)),
            ]
            .concat(),
        );
        let see_through = decode_image_file(&see_through).expect("lossy with alpha");
        assert_eq!(see_through.rgba[3], 128);

        // Many sets of codes, small and large, which the check and the
        // decoder have to read alike.
        for (stream, pixel) in [
            (test_files::grouped_stream(2000, 2000), [200, 100, 50, 255]),
            (test_files::wide_stream(600), [0, 0, 0, 255]),
        ] {
            let frame = test_files::lossless_frame(1, 1, &stream);
            let many = test_files::riff(&test_files::chunk(b"VP8L", &frame));
            assert_eq!(
                decode_image_file(&many).map(|image| image.rgba),
                Some(pixel.to_vec())
            );
        }
    }

    #[test]
    fn a_webp_that_would_cost_too_much_never_reaches_its_decoder() {
        use crate::terminal_images::webp_bounds::test_files::*;

        let lossy = |width, height| chunk(b"VP8 ", &lossy_frame(width, height));
        let oversized = riff(&[extended_header(0, 4000, 2001), lossy(16, 16)].concat());
        let large_frame = riff(&[extended_header(0, 16, 16), lossy(16383, 16383)].concat());
        let many_codes = riff(&chunk(
            b"VP8L",
            &lossless_frame(1, 1, &grouped_stream(65536, 0)),
        ));
        let large_tables = riff(&chunk(b"VP8L", &lossless_frame(1, 1, &wide_stream(4000))));
        let mut past_the_end = riff(
            &[
                extended_header(0x20, 16, 16),
                lossy(16, 16),
                [&b"ICCP"[..], &u32::MAX.to_le_bytes()].concat(),
            ]
            .concat(),
        );
        for file in [
            &oversized,
            &large_frame,
            &many_codes,
            &large_tables,
            &past_the_end,
        ] {
            assert!(image_decoder(file).is_none());
        }
        past_the_end.truncate(20);
        assert!(image_decoder(&past_the_end).is_none());
    }

    #[test]
    fn each_format_of_the_list_is_decoded() {
        let picture = image::RgbImage::from_pixel(7, 5, image::Rgb([200, 100, 50]));
        assert!(DECODED_FORMATS.contains(&ImageFormat::WebP));
        for format in DECODED_FORMATS {
            let mut bytes = Vec::new();
            picture
                .write_to(&mut Cursor::new(&mut bytes), format)
                .expect("encode");
            let decoded = decode_image_file(&bytes).expect("decoded");
            assert_eq!((decoded.width, decoded.height), (7, 5), "{format:?}");
            for (shown, wanted) in decoded.rgba.iter().zip([200u8, 100, 50, 255]) {
                assert!(shown.abs_diff(wanted) < 8, "{format:?}: {shown} {wanted}");
            }
        }
    }

    #[test]
    fn a_decoder_that_panics_has_refused_the_image() {
        let values: Vec<u8> = Vec::new();
        assert_eq!(refused_on_panic(|| Some(values[values.len()])), None);
        assert_eq!(refused_on_panic(|| Some(7)), Some(7));
    }

    /// A GIF whose only frame is `frame` in size, on a screen of `screen`.
    fn gif(frame: (u16, u16), screen: (u16, u16)) -> Vec<u8> {
        let mut bytes = Vec::new();
        image::RgbaImage::from_pixel(
            frame.0.into(),
            frame.1.into(),
            image::Rgba([200, 100, 50, 255]),
        )
        .write_to(&mut Cursor::new(&mut bytes), ImageFormat::Gif)
        .expect("encode");
        // The size of the screen comes right after the signature.
        bytes[6..8].copy_from_slice(&screen.0.to_le_bytes());
        bytes[8..10].copy_from_slice(&screen.1.to_le_bytes());
        bytes
    }

    #[test]
    fn a_gif_frame_larger_than_its_screen_is_refused() {
        assert_eq!(decode_image_file(&gif((11, 10), (10, 10))), None);
        assert_eq!(decode_image_file(&gif((2000, 2000), (10, 10))), None);

        let smaller = decode_image_file(&gif((4, 3), (10, 10))).expect("decoded");
        assert_eq!((smaller.width, smaller.height), (10, 10));
        assert_eq!(smaller.rgba[..4], [200, 100, 50, 255]);
    }

    /// `png` with a colour profile of `profile_bytes` zeros.
    fn with_color_profile(png: &[u8], profile_bytes: usize) -> Vec<u8> {
        use std::io::Write as _;
        // The signature and the header chunk, which a profile comes after.
        let (header, rest) = png.split_at(33);
        let mut encoder =
            flate2::write::ZlibEncoder::new(b"iCCPp\0\0".to_vec(), flate2::Compression::best());
        encoder
            .write_all(&vec![0; profile_bytes])
            .expect("compress");
        let chunk = encoder.finish().expect("compress");
        let mut checksum = flate2::Crc::new();
        checksum.update(&chunk);
        let length = (chunk.len() - 4) as u32;
        [
            header,
            &length.to_be_bytes(),
            &chunk,
            &checksum.sum().to_be_bytes(),
            rest,
        ]
        .concat()
    }

    #[test]
    fn a_png_colour_profile_is_not_inflated_past_the_limit() {
        let picture = png(3, 2, [10, 20, 30, 255]);
        let profile_length = |file: &[u8]| {
            image_decoder(file)
                .expect("a picture")
                .icc_profile()
                .expect("read")
                .map(|profile| profile.len())
        };
        assert_eq!(
            profile_length(&with_color_profile(&picture, 1000)),
            Some(1000)
        );

        // What the pixels take is not the profile's to have as well.
        assert_eq!(
            profile_length(&with_color_profile(&picture, 8_000_000)),
            None
        );

        let oversized = with_color_profile(&picture, 100_000_000);
        assert!(oversized.len() < 200_000);
        assert_eq!(profile_length(&oversized), None);
        // The picture itself is sound, and shown without the profile.
        assert_eq!(
            decode_image_file(&oversized).map(|image| image.rgba),
            Some([10, 20, 30, 255].repeat(6))
        );
    }

    #[test]
    fn an_image_longer_than_a_texture_can_be_is_not_kept() {
        assert!(DecodedImage::from_rgba(MAX_IMAGE_SIDE, 1, vec![0; 4 * 8192]).is_some());
        assert_eq!(
            DecodedImage::from_rgba(MAX_IMAGE_SIDE + 1, 1, vec![0; 4 * 8193]),
            None
        );
        assert_eq!(
            DecodedImage::from_rgba(1, MAX_IMAGE_SIDE + 1, vec![0; 4 * 8193]),
            None
        );
        assert!(DecodedImage::from_rgb(1, MAX_IMAGE_SIDE, &vec![0; 3 * 8192]).is_some());
        assert_eq!(
            DecodedImage::from_rgb(1, MAX_IMAGE_SIDE + 1, &vec![0; 3 * 8193]),
            None
        );
        assert_eq!(
            decode_image_file(&png(MAX_IMAGE_SIDE + 1, 1, [1, 2, 3, 255])),
            None
        );
        assert!(decode_image_file(&png(MAX_IMAGE_SIDE, 1, [1, 2, 3, 255])).is_some());
    }

    #[test]
    fn raw_pixels_must_match_the_size_they_claim() {
        assert!(DecodedImage::from_rgba(2, 1, vec![0; 8]).is_some());
        assert_eq!(DecodedImage::from_rgba(2, 1, vec![0; 7]), None);
        assert_eq!(DecodedImage::from_rgba(0, 1, Vec::new()), None);
        assert_eq!(
            DecodedImage::from_rgba(u32::MAX, u32::MAX, Vec::new()),
            None
        );
        assert_eq!(
            DecodedImage::from_rgb(1, 2, &[1, 2, 3, 4, 5, 6]).map(|image| image.rgba),
            Some(vec![1, 2, 3, 255, 4, 5, 6, 255])
        );
        assert_eq!(DecodedImage::from_rgb(1, 2, &[1, 2, 3]), None);
    }

    #[test]
    fn inflating_refuses_more_than_it_is_allowed() {
        use std::io::Write as _;
        let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
        encoder.write_all(&[7; 1000]).expect("compress");
        let compressed = encoder.finish().expect("compress");

        assert_eq!(inflate(&compressed, 1000), Some(vec![7; 1000]));
        assert_eq!(inflate(&compressed, 999), None);
        assert_eq!(inflate(&compressed, 5000), Some(vec![7; 1000]));
        assert_eq!(inflate(b"not zlib", 8), None);
    }
}
