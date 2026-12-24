use super::picture::Pixel;
use super::*;
use crate::terminal_images::webp_bounds::test_files::{
    Bits, chunk, encoded, grouped_stream, lossless_frame, paired_stream, riff, wide_stream,
};

#[test]
fn the_tables_of_every_set_the_picture_names_are_added_up() {
    // A set of single symbols has no table.
    for groups in [1, 2, 300, 65536] {
        assert_eq!(
            code_table_bytes(&grouped_stream(groups, groups), 1, 1),
            Some(u64::from(groups) * GROUP_BYTES),
            "{groups}"
        );
    }
    // Tables of 1024 entries of four bytes, and two nodes of sixteen for each
    // of 128 and of 32 symbols with codes longer than ten bits.
    let wide_set = GROUP_BYTES + 4 * (4096 + 32 * 128) + (4096 + 32 * 32);
    assert_eq!(code_table_bytes(&wide_stream(3), 1, 1), Some(3 * wide_set));
}

#[test]
fn a_code_of_two_symbols_is_counted_with_the_nodes_its_decoder_gives_it() {
    // Three nodes of sixteen bytes and a table of two entries of four.
    let set = GROUP_BYTES + 5 * (3 * 16 + 2 * 4);
    assert_eq!(code_table_bytes(&paired_stream(3), 1, 1), Some(3 * set));
}

#[test]
fn a_stream_as_the_image_crate_writes_it_is_read() {
    // Its transforms and written-out codes come before the number.
    for (width, height) in [(1, 1), (17, 5), (300, 200)] {
        let file = encoded(width, height);
        // Past the headers of the file, the chunk and the picture.
        let stream = file.get(25..).expect("a stream");
        assert!(code_table_bytes(stream, width, height).is_some());
    }
}

#[test]
fn a_stream_that_stops_or_contradicts_itself_is_not_read() {
    let stream = grouped_stream(2, 2);
    for length in 0..stream.len() - 1 {
        assert_eq!(code_table_bytes(&stream[..length], 1, 1), None, "{length}");
    }
    // The same transform twice.
    assert_eq!(code_table_bytes(&[0b101_101, 0], 4, 4), None);
    // A colour cache of twelve bits, and of none.
    assert_eq!(code_table_bytes(&[0b11_0010, 0], 4, 4), None);
    assert_eq!(code_table_bytes(&[0b00_0010, 0], 4, 4), None);
    // Bytes of every value, to be refused or counted and never to panic.
    for value in 0..=u8::MAX {
        let noise: Vec<u8> = (0..4096u32)
            .map(|index| value.wrapping_add((index * 31) as u8))
            .collect();
        code_table_bytes(&noise, 8192, 976);
        code_table_bytes(&[value; 64], 8192, 976);
    }
}

/// What the decoder itself makes of the picture in `stream`.
fn decoded(width: u32, height: u32, stream: &[u8]) -> Vec<Pixel> {
    let file = riff(&chunk(b"VP8L", &lossless_frame(width, height, stream)));
    image::load_from_memory_with_format(&file, image::ImageFormat::WebP)
        .expect("a file the decoder takes")
        .to_rgba8()
        .pixels()
        .map(|pixel| pixel.0)
        .collect()
}

/// Checks a picture of `width` by `height`, whose pixels `write` writes and
/// returns: that it is read as written, that the decoder reads the same, and
/// that the sets it names are counted when it says which set each block uses.
fn check_picture(
    cache_bits: Option<u32>,
    width: u32,
    height: u32,
    write: impl Fn(&mut Bits) -> Vec<Pixel>,
) {
    let mut alone = Bits::default();
    alone.cache_header(cache_bits).full_codes(cache_bits);
    let pixels = write(&mut alone);
    let bytes = alone.bytes();
    let read = read_picture(&mut BitReader::new(&bytes), width, height);
    assert_eq!(read.as_ref(), Some(&pixels));

    // As the picture itself: no transform, and one set of codes.
    let mut main = Bits::default();
    main.push(0, 1).cache_header(cache_bits).push(0, 1);
    write(main.full_codes(cache_bits));
    assert_eq!(decoded(width, height, &main.bytes()), pixels);

    // As the choice of sets: its red and green name one, and the bytes to
    // come hold as many as the highest names.
    let groups = pixels
        .iter()
        .map(|&[red, green, ..]| u32::from(u16::from_be_bytes([red, green])) + 1)
        .max()
        .expect("a pixel");
    let mut choice = Bits::default();
    choice.push(0, 1).push(0, 1).push(1, 1).push(0, 3);
    write(choice.cache_header(cache_bits).full_codes(cache_bits));
    for _ in 0..groups {
        choice.flat([200, 100, 50, 255]);
    }
    let stream = choice.bytes();
    assert_eq!(
        decoded(width * 4, height * 4, &stream).len(),
        pixels.len() * 16
    );
    assert_eq!(
        code_table_bytes(&stream, width * 4, height * 4),
        Some(u64::from(groups) * GROUP_BYTES)
    );
}

#[test]
fn back_references_are_read_as_their_decoder_reads_them() {
    check_picture(None, 16, 16, |bits| {
        let mut pixels = Vec::new();
        // No two alike, so that a copy from the wrong place shows.
        for index in 0..40 {
            let pixel = [0, 1 + index % 3, index, 255];
            bits.literal(None, pixel);
            pixels.push(pixel);
        }
        // Length, distance code, and how many pixels back the format says
        // that code is in a picture sixteen wide.
        for (length, code, back) in [
            (2, 2, 1),
            (130, 148, 28),
            (20, 1, 16),
            (3, 4, 15),
            (7, 5, 32),
            (13, 270, 150),
            (40, 121, 1),
        ] {
            bits.copy(None, length, code);
            for _ in 0..length {
                pixels.push(pixels[pixels.len() - back]);
            }
        }
        // After the copies, the pixel that names the last set.
        let last = [0, 9, 99, 255];
        bits.literal(None, last);
        pixels.push(last);
        pixels
    });
}

#[test]
fn the_colour_cache_is_read_as_its_decoder_reads_it() {
    for cache_bits in [1, 4, 7] {
        let slot = |[red, green, blue, alpha]: Pixel| {
            let color = u32::from_be_bytes([alpha, red, green, blue]);
            (0x1e35_a7bd_u32.wrapping_mul(color) >> (32 - cache_bits)) as usize
        };
        let colors = |same: bool, as_that: Pixel| {
            (0..=255u8)
                .flat_map(|blue| (2..9).map(move |green| [0, green, blue, 255]))
                .find(|&pixel| (slot(pixel) == slot(as_that)) == same)
                .expect("such a colour")
        };
        let first = [0, 1, 0, 255];
        // Takes the slot of the first, and one that does not.
        let second = colors(true, first);
        let other = colors(false, first);
        let last = [0, 9, 99, 255];
        check_picture(Some(cache_bits), 4, 2, |bits| {
            let cache = Some(cache_bits);
            bits.literal(cache, first)
                .literal(cache, second)
                .literal(cache, other)
                .cached(cache, slot(first))
                .cached(cache, slot(other))
                // Copied from five back, the first takes its slot again.
                .copy(cache, 1, 125)
                .cached(cache, slot(first))
                .literal(cache, last);
            vec![first, second, other, second, other, first, first, last]
        });
    }
}

#[test]
fn a_palette_narrows_the_pictures_that_follow_it() {
    for (colors, width) in [
        (1, 32),
        (2, 32),
        (3, 64),
        (4, 64),
        (5, 128),
        (16, 128),
        (17, 256),
        (256, 256),
    ] {
        // Which set each block of four by four uses: one for each block of
        // the narrowed picture, each block its own.
        let blocks: u32 = width / 4;
        let mut bits = Bits::default();
        bits.push(1, 1).push(3, 2).push(colors - 1, 8);
        bits.push(0, 1).flat([1, 0, 3, 255]);
        bits.push(0, 1).push(0, 1).push(1, 1).push(0, 3);
        bits.cache_header(None).full_codes(None);
        for block in 0..blocks {
            bits.literal(None, [0, block as u8, 0, 255]);
        }
        for _ in 0..blocks {
            bits.flat([0, 0, 0, 255]);
        }
        let stream = bits.bytes();

        assert_eq!(decoded(256, 4, &stream).len(), 1024, "{colors}");
        assert_eq!(
            code_table_bytes(&stream, 256, 4),
            Some(u64::from(blocks) * GROUP_BYTES),
            "{colors}"
        );
    }
}
