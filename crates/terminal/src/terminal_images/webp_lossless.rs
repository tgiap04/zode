//! Reads a lossless WebP bitstream up to its pixels, to add up the code tables
//! its decoder would build. It reads the way `image-webp` does, so that both
//! find the same codes.

mod huffman;
mod picture;

use huffman::{BitReader, Code};
use picture::read_picture;

/// The most the codes of one picture may take in its decoder. A few bytes
/// describe a large table and a picture may ask for 65,536 sets of five, but
/// libwebp's tables are small: 1,395 sets it wrote took under 5 MB.
const MAX_CODE_TABLE_BYTES: u64 = 32 * 1024 * 1024;
/// What a set of codes takes besides its tables.
const GROUP_BYTES: u64 = 320;

/// The alphabets of one set: green with lengths and colour cache entries, red,
/// blue, alpha and distance.
const ALPHABETS: [usize; 5] = [256 + 24, 256, 256, 256, 40];
const LENGTH_SYMBOLS: usize = 24;
const MAX_CACHE_BITS: u32 = 11;

/// What the codes of the picture of `width` by `height` pixels in `stream`
/// take in its decoder. `None` for a stream that cannot be read up to its
/// pixels, or one that would take more than `MAX_CODE_TABLE_BYTES`.
pub fn code_table_bytes(stream: &[u8], width: u32, height: u32) -> Option<u64> {
    let mut reader = BitReader::new(stream);
    let width = skip_transforms(&mut reader, width, height)?;
    let cache_bits = read_cache_bits(&mut reader)?;
    let mut groups = 1;
    if reader.read(1)? == 1 {
        // Which set each block of pixels uses is itself written as a picture.
        let block = reader.read(3)? + 2;
        let choice = read_picture(
            &mut reader,
            subsampled(width, block),
            subsampled(height, block),
        )?;
        let highest = choice
            .iter()
            .map(|&[red, green, ..]| u32::from(u16::from_be_bytes([red, green])))
            .max()
            .unwrap_or_default();
        groups = highest + 1;
    }

    let mut bytes = 0;
    for _ in 0..groups {
        bytes += GROUP_BYTES;
        for code in read_group(&mut reader, cache_bits)? {
            bytes += code.table_bytes();
        }
        if bytes > MAX_CODE_TABLE_BYTES {
            return None;
        }
    }
    Some(bytes)
}

/// The five codes of a set.
fn read_group(reader: &mut BitReader, cache_bits: Option<u32>) -> Option<[Code; 5]> {
    let cached = cache_bits.map_or(0, |bits| 1 << bits);
    let [green, red, blue, alpha, distance] = ALPHABETS;
    Some([
        Code::read(reader, green + cached)?,
        Code::read(reader, red)?,
        Code::read(reader, blue)?,
        Code::read(reader, alpha)?,
        Code::read(reader, distance)?,
    ])
}

/// Reads past the transforms. Returns the width of the picture they leave.
fn skip_transforms(reader: &mut BitReader, mut width: u32, height: u32) -> Option<u32> {
    let mut seen = [false; 4];
    while reader.read(1)? == 1 {
        let kind = reader.read(2)?;
        let already = seen.get_mut(usize::try_from(kind).ok()?)?;
        if std::mem::replace(already, true) {
            return None;
        }
        match kind {
            // Prediction and colour: one value for each block of pixels.
            0 | 1 => {
                let block = reader.read(3)? + 2;
                read_picture(reader, subsampled(width, block), subsampled(height, block))?;
            }
            // Green taken from red and blue: nothing to read.
            2 => {}
            // A palette, which may pack several pixels into one.
            _ => {
                let colors = reader.read(8)? + 1;
                read_picture(reader, colors, 1)?;
                let packing = match colors {
                    0..=2 => 3,
                    3..=4 => 2,
                    5..=16 => 1,
                    _ => 0,
                };
                width = subsampled(width, packing);
            }
        }
    }
    Some(width)
}

fn subsampled(length: u32, bits: u32) -> u32 {
    length.div_ceil(1 << bits)
}

fn read_cache_bits(reader: &mut BitReader) -> Option<Option<u32>> {
    if reader.read(1)? == 0 {
        return Some(None);
    }
    let bits = reader.read(4)?;
    (1..=MAX_CACHE_BITS).contains(&bits).then_some(Some(bits))
}

#[cfg(test)]
mod tests;
