use super::test_files::*;
use super::*;

const HAS_ALPHA: u8 = 0x10;
const ANIMATED: u8 = 0x02;

fn refused(file: &[u8]) -> bool {
    bounded_webp(file).is_none()
}

fn lossy(width: u16, height: u16) -> Vec<u8> {
    chunk(b"VP8 ", &lossy_frame(width, height))
}

fn lossless(width: u32, height: u32) -> Vec<u8> {
    chunk(
        b"VP8L",
        &lossless_frame(width, height, &grouped_stream(1, 1)),
    )
}

/// Sixteen by sixteen pixels, lossy, with its transparency kept apart.
fn extended(alpha: &[u8]) -> Vec<u8> {
    riff(
        &[
            extended_header(HAS_ALPHA, 16, 16),
            chunk(b"ALPH", alpha),
            lossy(16, 16),
        ]
        .concat(),
    )
}

#[test]
fn a_file_within_the_limits_is_handed_on_without_what_follows_it() {
    let raw_alpha = [&[0][..], &[128; 256]].concat();
    for file in [
        riff(&lossy(16, 16)),
        riff(&lossless(16, 16)),
        encoded(17, 5),
        extended(&raw_alpha),
    ] {
        assert_eq!(bounded_webp(&file), Some(file.as_slice()));
        // What lies past the size the file gives for itself was not checked,
        // so the decoder does not get it either.
        let with_more = [file.as_slice(), &lossless(16, 16)].concat();
        assert_eq!(bounded_webp(&with_more), Some(file.as_slice()));
    }
}

#[test]
fn a_picture_over_the_limits_is_refused_by_its_header() {
    // One row over eight million pixels, and one column over the longest side.
    for (width, height) in [(4000, 2001), (8193, 1), (1, 8193), (16384, 16384)] {
        let canvas = [extended_header(0, width, height), lossy(16, 16)].concat();
        assert!(refused(&riff(&canvas)), "canvas {width}x{height}");
        assert!(
            refused(&riff(&lossless(width, height))),
            "lossless {width}x{height}"
        );
    }
    assert!(refused(&riff(&lossy(4000, 2001))));
    assert!(refused(&riff(&lossy(0, 16))));
    assert!(refused(&riff(
        &[extended_header(0, 1 << 24, 1 << 24), lossy(16, 16)].concat()
    )));
}

#[test]
fn a_file_cut_short_anywhere_is_refused() {
    for file in [riff(&lossy(16, 16)), encoded(9, 9), extended(&[0; 257])] {
        for length in 0..file.len() {
            assert!(refused(&file[..length]), "{length} of {}", file.len());
        }
    }
}

#[test]
fn a_chunk_that_claims_more_than_the_file_holds_is_refused() {
    let claim = |name: &[u8; 4], length: u32| [name, &length.to_le_bytes()[..]].concat();
    let picture = lossless(16, 16);
    for length in [1, 1000, u32::MAX - 8, u32::MAX] {
        // The decoder would set this much aside before reading a byte of it.
        let profile = [
            extended_header(0x20, 16, 16),
            picture.clone(),
            claim(b"ICCP", length),
        ]
        .concat();
        assert!(refused(&riff(&profile)), "{length}");
        assert!(refused(&riff(&claim(b"VP8L", length))), "{length}");
        let mut file = riff(&picture);
        file[4..8].copy_from_slice(&length.max(1000).to_le_bytes());
        assert!(refused(&file), "{length}");
    }
    // Too short to be a chunk.
    let stray = [extended_header(0, 16, 16), picture, b"ICC".to_vec()].concat();
    assert!(refused(&riff(&stray)));
}

#[test]
fn a_frame_that_is_not_the_size_of_its_canvas_is_refused() {
    // Fifty bytes of canvas and frame header ask the lossy decoder for some
    // four hundred megabytes before it compares the two.
    let bomb = riff(&[extended_header(0, 16, 16), lossy(16383, 16383)].concat());
    assert!(refused(&bomb));
    let smaller = riff(&[extended_header(0, 16, 16), lossy(8, 16)].concat());
    assert!(refused(&smaller));
    let other = riff(&[extended_header(0, 16, 16), lossless(32, 16)].concat());
    assert!(refused(&other));
}

#[test]
fn an_animation_or_more_than_one_picture_is_refused() {
    let animation = [
        extended_header(ANIMATED, 16, 16),
        chunk(b"ANIM", &[0; 6]),
        chunk(b"ANMF", &[0; 16]),
    ]
    .concat();
    assert!(refused(&riff(&animation)));
    // Without the flag the decoder still looks into a frame chunk, and takes
    // from it the parts it did not find outside.
    for extra in [
        chunk(b"ANMF", &[0; 40]),
        chunk(b"ANIM", &[0; 6]),
        lossy(16, 16),
        lossless(16, 16),
    ] {
        let file = [extended_header(0, 16, 16), lossy(16, 16), extra].concat();
        assert!(refused(&riff(&file)));
    }
    let twice = [
        extended_header(HAS_ALPHA, 16, 16),
        chunk(b"ALPH", &[0; 257]),
        chunk(b"ALPH", &[0; 257]),
        lossy(16, 16),
    ]
    .concat();
    assert!(refused(&riff(&twice)));
    assert!(refused(&riff(&extended_header(0, 16, 16))));
    assert!(refused(&riff(&chunk(b"ICCP", &[0; 8]))));
}

#[test]
fn a_lossless_picture_whose_code_tables_would_be_too_large_is_refused() {
    let picture = |stream: &[u8]| riff(&chunk(b"VP8L", &lossless_frame(1, 1, stream)));
    // More sets than libwebp was seen to write, all of them small.
    assert!(!refused(&picture(&grouped_stream(2000, 2000))));
    // 38,208 bytes of tables to each of these sets, from 640 bytes of file:
    // 878 of them fit in 32 MiB, and one more does not.
    assert!(!refused(&picture(&wide_stream(878))));
    let large = picture(&wide_stream(879));
    assert!(large.len() < 600 * 1024, "{}", large.len());
    assert!(refused(&large));
    // Codes of two symbols have small tables, and nodes beside them.
    assert!(refused(&picture(&paired_stream(65536))));
    // A few dozen bytes that ask for every set there can be.
    let tiny = picture(&grouped_stream(65536, 0));
    assert!(tiny.len() < 64, "{}", tiny.len());
    assert!(refused(&tiny));
}

#[test]
fn lossless_transparency_is_checked_like_a_lossless_picture() {
    // Its first byte says that it is compressed as `VP8L` is, without the
    // header that names a size.
    let see_through = |stream: &[u8]| {
        riff(
            &[
                extended_header(HAS_ALPHA, 1, 1),
                chunk(b"ALPH", &[&[1][..], stream].concat()),
                lossy(1, 1),
            ]
            .concat(),
        )
    };
    assert!(!refused(&see_through(&grouped_stream(2, 2))));
    assert!(refused(&see_through(&wide_stream(4000))));
    assert!(refused(&see_through(&grouped_stream(65536, 0))));
    // Methods of compression there are none of.
    assert!(refused(&extended(&[2, 0, 0])));
    assert!(refused(&extended(&[])));
}
