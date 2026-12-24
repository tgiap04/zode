//! Checks what a WebP file claims before its decoder sees it. The decoder
//! allocates by those claims and takes no limit for them: by the size of a
//! chunk before reading it, by the size of a lossy frame before comparing it
//! with the canvas, and by the codes a lossless stream describes.

use super::image_decoding::pixel_count;
use super::webp_lossless::code_table_bytes;

const HEADER_BYTES: usize = 12;
const ANIMATION_FLAG: u8 = 0x02;
const LOSSLESS_HEADER_BYTES: usize = 5;

type Size = (u32, u32);

/// The part of `bytes` that may be handed to the decoder: a still picture
/// within the limits of every other format. `None` for any other file.
pub fn bounded_webp(bytes: &[u8]) -> Option<&[u8]> {
    if bytes.get(..4)? != b"RIFF" || bytes.get(8..HEADER_BYTES)? != b"WEBP" {
        return None;
    }
    let length = usize::try_from(little_endian(bytes.get(4..8)?))
        .ok()?
        .checked_add(8)?;
    let file = bytes.get(..length)?;
    let mut rest = file.get(HEADER_BYTES..)?;
    let (name, payload) = next_chunk(&mut rest)?;
    match name {
        b"VP8 " => {
            lossy_size(payload)?;
        }
        b"VP8L" => {
            lossless_size(payload)?;
        }
        b"VP8X" => check_extended(payload, rest)?,
        _ => return None,
    }
    Some(file)
}

fn check_extended(header: &[u8], mut rest: &[u8]) -> Option<()> {
    if header.first()? & ANIMATION_FLAG != 0 {
        return None;
    }
    let canvas = (
        little_endian(header.get(4..7)?) + 1,
        little_endian(header.get(7..10)?) + 1,
    );
    pixel_count(canvas.0, canvas.1)?;

    let (mut lossy, mut lossless, mut alpha) = (None, None, None);
    while !rest.is_empty() {
        let (name, payload) = next_chunk(&mut rest)?;
        let slot = match name {
            b"VP8 " => &mut lossy,
            b"VP8L" => &mut lossless,
            b"ALPH" => &mut alpha,
            b"ANIM" | b"ANMF" => return None,
            _ => continue,
        };
        // The decoder reads the first of each, and only that one was checked.
        if slot.replace(payload).is_some() {
            return None;
        }
    }
    let size = match (lossy, lossless) {
        (Some(lossy), None) => lossy_size(lossy)?,
        (None, Some(lossless)) => lossless_size(lossless)?,
        _ => return None,
    };
    if size != canvas {
        return None;
    }
    match alpha {
        Some(alpha) => check_alpha(alpha, canvas),
        None => Some(()),
    }
}

/// The size a lossy key frame gives itself.
fn lossy_size(frame: &[u8]) -> Option<Size> {
    if frame.first()? & 1 != 0 || frame.get(3..6)? != [0x9d, 0x01, 0x2a] {
        return None;
    }
    // The two bits above the fourteen of a side ask for upscaling.
    let side = |bytes: &[u8]| little_endian(bytes) & 0x3fff;
    let size = (side(frame.get(6..8)?), side(frame.get(8..10)?));
    pixel_count(size.0, size.1)?;
    Some(size)
}

/// The size of a lossless picture, once the codes it asks for are measured.
fn lossless_size(picture: &[u8]) -> Option<Size> {
    if *picture.first()? != 0x2f {
        return None;
    }
    let header = little_endian(picture.get(1..LOSSLESS_HEADER_BYTES)?);
    if header >> 29 != 0 {
        return None;
    }
    let size = ((header & 0x3fff) + 1, ((header >> 14) & 0x3fff) + 1);
    pixel_count(size.0, size.1)?;
    check_codes(picture.get(LOSSLESS_HEADER_BYTES..)?, size)?;
    Some(size)
}

/// Transparency kept apart from a lossy frame is stored as it is or as a
/// lossless stream without the header.
fn check_alpha(alpha: &[u8], size: Size) -> Option<()> {
    let (info, data) = alpha.split_first()?;
    match info & 0b11 {
        0 => Some(()),
        1 => check_codes(data, size),
        _ => None,
    }
}

fn check_codes(stream: &[u8], (width, height): Size) -> Option<()> {
    code_table_bytes(stream, width, height).map(|_| ())
}

/// The name and payload of the chunk `rest` begins with, and moves past it.
/// `None` when `rest` does not hold the whole of one.
fn next_chunk<'a>(rest: &mut &'a [u8]) -> Option<(&'a [u8], &'a [u8])> {
    let name = rest.get(..4)?;
    let length = usize::try_from(little_endian(rest.get(4..8)?)).ok()?;
    let end = length.checked_add(8)?;
    let payload = rest.get(8..end)?;
    // A chunk of odd length is followed by a byte of padding.
    *rest = rest.get(end.checked_add(length % 2)?..).unwrap_or_default();
    Some((name, payload))
}

/// `bytes`, of which there are at most four, as a number.
fn little_endian(bytes: &[u8]) -> u32 {
    bytes
        .iter()
        .rev()
        .fold(0, |number, byte| number << 8 | u32::from(*byte))
}

#[cfg(test)]
pub(crate) mod test_files;

#[cfg(test)]
mod tests;
