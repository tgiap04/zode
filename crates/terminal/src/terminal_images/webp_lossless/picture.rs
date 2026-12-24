//! Reads the small pictures the header of a lossless WebP holds: what each
//! transform applies where, a palette, and which set of codes each block uses.

use super::huffman::BitReader;
use super::{LENGTH_SYMBOLS, read_cache_bits, read_group};

/// Red, green, blue and alpha.
pub type Pixel = [u8; 4];

/// Where the first 120 distance codes point, as columns and rows back.
#[rustfmt::skip]
const DISTANCE_MAP: [(i8, i8); 120] = [
    (0, 1),  (1, 0),  (1, 1),  (-1, 1), (0, 2),  (2, 0),  (1, 2),  (-1, 2),
    (2, 1),  (-2, 1), (2, 2),  (-2, 2), (0, 3),  (3, 0),  (1, 3),  (-1, 3),
    (3, 1),  (-3, 1), (2, 3),  (-2, 3), (3, 2),  (-3, 2), (0, 4),  (4, 0),
    (1, 4),  (-1, 4), (4, 1),  (-4, 1), (3, 3),  (-3, 3), (2, 4),  (-2, 4),
    (4, 2),  (-4, 2), (0, 5),  (3, 4),  (-3, 4), (4, 3),  (-4, 3), (5, 0),
    (1, 5),  (-1, 5), (5, 1),  (-5, 1), (2, 5),  (-2, 5), (5, 2),  (-5, 2),
    (4, 4),  (-4, 4), (3, 5),  (-3, 5), (5, 3),  (-5, 3), (0, 6),  (6, 0),
    (1, 6),  (-1, 6), (6, 1),  (-6, 1), (2, 6),  (-2, 6), (6, 2),  (-6, 2),
    (4, 5),  (-4, 5), (5, 4),  (-5, 4), (3, 6),  (-3, 6), (6, 3),  (-6, 3),
    (0, 7),  (7, 0),  (1, 7),  (-1, 7), (5, 5),  (-5, 5), (7, 1),  (-7, 1),
    (4, 6),  (-4, 6), (6, 4),  (-6, 4), (2, 7),  (-2, 7), (7, 2),  (-7, 2),
    (3, 7),  (-3, 7), (7, 3),  (-7, 3), (5, 6),  (-5, 6), (6, 5),  (-6, 5),
    (8, 0),  (4, 7),  (-4, 7), (7, 4),  (-7, 4), (8, 1),  (8, 2),  (6, 6),
    (-6, 6), (8, 3),  (5, 7),  (-5, 7), (7, 5),  (-7, 5), (8, 4),  (6, 7),
    (-6, 7), (7, 6),  (-7, 6), (8, 5),  (7, 7),  (-7, 7), (8, 6),  (8, 7),
];

/// The pixels last seen, by a hash of their colour.
struct ColorCache {
    bits: u32,
    pixels: Vec<Pixel>,
}

impl ColorCache {
    fn new(bits: u32) -> Self {
        Self {
            bits,
            pixels: vec![[0; 4]; 1 << bits],
        }
    }

    fn insert(&mut self, pixel: Pixel) {
        let [red, green, blue, alpha] = pixel;
        let color = u32::from_be_bytes([alpha, red, green, blue]);
        let slot = 0x1e35_a7bd_u32.wrapping_mul(color) >> (32 - self.bits);
        if let Some(entry) = usize::try_from(slot)
            .ok()
            .and_then(|slot| self.pixels.get_mut(slot))
        {
            *entry = pixel;
        }
    }
}

/// Reads one of those pictures, which has a single set of codes.
pub fn read_picture(reader: &mut BitReader, width: u32, height: u32) -> Option<Vec<Pixel>> {
    let cache_bits = read_cache_bits(reader)?;
    let [green, red, blue, alpha, distance] = read_group(reader, cache_bits)?;

    let total = usize::try_from(u64::from(width) * u64::from(height)).ok()?;
    let mut cache = cache_bits.map(ColorCache::new);
    let mut pixels: Vec<Pixel> = Vec::with_capacity(total);
    while pixels.len() < total {
        let symbol = usize::from(green.symbol(reader)?);
        if let Ok(value) = u8::try_from(symbol) {
            let pixel = [
                u8::try_from(red.symbol(reader)?).ok()?,
                value,
                u8::try_from(blue.symbol(reader)?).ok()?,
                u8::try_from(alpha.symbol(reader)?).ok()?,
            ];
            pixels.push(pixel);
            if let Some(cache) = cache.as_mut() {
                cache.insert(pixel);
            }
        } else if symbol < 256 + LENGTH_SYMBOLS {
            let length = read_prefixed(reader, u32::try_from(symbol - 256).ok()?)?;
            let code = u32::from(distance.symbol(reader)?);
            let back = pixel_distance(width, read_prefixed(reader, code)?)?;
            if pixels.len() < back || total - pixels.len() < length {
                return None;
            }
            for _ in 0..length {
                let pixel = *pixels.get(pixels.len() - back)?;
                pixels.push(pixel);
                // The decoder fills a run of one pixel without touching the
                // cache, which changes what a later entry holds.
                if back > 1
                    && let Some(cache) = cache.as_mut()
                {
                    cache.insert(pixel);
                }
            }
        } else {
            let entry = symbol - 256 - LENGTH_SYMBOLS;
            pixels.push(*cache.as_ref()?.pixels.get(entry)?);
        }
    }
    Some(pixels)
}

/// A length or a distance code: a small value, or a range and bits into it.
fn read_prefixed(reader: &mut BitReader, prefix: u32) -> Option<usize> {
    if prefix < 4 {
        return usize::try_from(prefix + 1).ok();
    }
    let extra = (prefix - 2) >> 1;
    let offset = (2 + (prefix & 1)).checked_shl(extra)?;
    usize::try_from(offset + reader.read(extra)? + 1).ok()
}

/// How many pixels back a distance code points in a picture `width` wide.
fn pixel_distance(width: u32, code: usize) -> Option<usize> {
    if code > DISTANCE_MAP.len() {
        return Some(code - DISTANCE_MAP.len());
    }
    let (columns, rows) = *DISTANCE_MAP.get(code.checked_sub(1)?)?;
    let back = i64::from(columns) + i64::from(rows) * i64::from(width);
    usize::try_from(back.max(1)).ok()
}
