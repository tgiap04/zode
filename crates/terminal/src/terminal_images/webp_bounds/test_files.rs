//! WebP files written a chunk and a bit at a time, to claim what a test needs.

use std::io::Cursor;

pub fn chunk(name: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut bytes = [name, &(payload.len() as u32).to_le_bytes()[..], payload].concat();
    bytes.resize(bytes.len() + payload.len() % 2, 0);
    bytes
}

pub fn riff(chunks: &[u8]) -> Vec<u8> {
    let length = chunks.len() as u32 + 4;
    [b"RIFF", &length.to_le_bytes()[..], b"WEBP", chunks].concat()
}

/// The header chunk of the extended format.
pub fn extended_header(flags: u8, width: u32, height: u32) -> Vec<u8> {
    let side = |length: u32| (length - 1).to_le_bytes();
    let payload = [&[flags, 0, 0, 0][..], &side(width)[..3], &side(height)[..3]].concat();
    chunk(b"VP8X", &payload)
}

/// A lossy key frame. Every choice in it is the one a zero stands for, so
/// what follows its header is zeros.
pub fn lossy_frame(width: u16, height: u16) -> Vec<u8> {
    let mut frame = [
        &[0x10, 0x20, 0x00, 0x9d, 0x01, 0x2a][..],
        &width.to_le_bytes(),
        &height.to_le_bytes(),
    ]
    .concat();
    frame.resize(frame.len() + 512, 0);
    frame
}

#[derive(Default)]
pub struct Bits {
    bytes: Vec<u8>,
    written: usize,
}

impl Bits {
    pub fn push(&mut self, value: u32, count: u32) -> &mut Self {
        for index in 0..count {
            if self.written.is_multiple_of(8) {
                self.bytes.push(0);
            }
            if let Some(last) = self.bytes.last_mut() {
                *last |= (((value >> index) & 1) as u8) << (self.written % 8);
            }
            self.written += 1;
        }
        self
    }

    /// A code of one symbol, which then takes no bits to read.
    fn single(&mut self, symbol: u8) -> &mut Self {
        self.push(1, 1).push(0, 1).push(1, 1).push(symbol.into(), 8)
    }

    /// The five codes that draw every pixel as `rgba`.
    pub fn flat(&mut self, [red, green, blue, alpha]: [u8; 4]) -> &mut Self {
        self.single(green)
            .single(red)
            .single(blue)
            .single(alpha)
            .single(0)
    }

    pub fn bytes(&self) -> Vec<u8> {
        self.bytes.clone()
    }
}

/// The bitstream of a picture of one by one pixel that tells its decoder to
/// build `groups` sets of codes, and holds `written` of them.
pub fn grouped_stream(groups: u32, written: u32) -> Vec<u8> {
    let mut bits = Bits::default();
    // No transform, no colour cache, codes chosen by a picture of their own
    // with one pixel for each four by four.
    bits.push(0, 1).push(0, 1).push(1, 1).push(0, 3);
    // That picture has no cache either, and its red and green name the last set.
    let last = (groups - 1).to_be_bytes();
    bits.push(0, 1).flat([last[2], last[3], 0, 0]);
    for _ in 0..written {
        bits.flat([200, 100, 50, 255]);
    }
    bits.bytes()
}

/// The longest codes for short descriptions: seven of one to seven bits, and
/// the rest of the room shared out among codes of `long` bits.
fn wide_lengths(alphabet: usize, long: u32) -> Vec<u32> {
    let many = 1 << (long - 7);
    (0..alphabet)
        .map(|symbol| match symbol {
            0..7 => symbol as u32 + 1,
            _ if symbol < 7 + many => long,
            _ => 0,
        })
        .collect()
}

impl Bits {
    /// A code written out by its lengths, each as four bits.
    fn written_out(&mut self, lengths: &[u32]) -> &mut Self {
        // Not a simple code; all nineteen lengths of the code of lengths.
        self.push(0, 1).push(15, 4);
        for symbol in [
            17, 18, 0, 1, 2, 3, 4, 5, 16, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15,
        ] {
            self.push(if symbol < 16 { 4 } else { 0 }, 3);
        }
        // As many lengths as the alphabet has symbols.
        self.push(0, 1);
        for &length in lengths {
            for bit in (0..4).rev() {
                self.push(length >> bit, 1);
            }
        }
        self
    }
}

/// As `grouped_stream`, with every set made of codes whose tables are large.
pub fn wide_stream(groups: u32) -> Vec<u8> {
    let mut bits = Bits::default();
    bits.push(0, 1).push(0, 1).push(1, 1).push(0, 3);
    let last = (groups - 1).to_be_bytes();
    bits.push(0, 1).flat([last[2], last[3], 0, 0]);
    let codes = [
        wide_lengths(280, 14),
        wide_lengths(256, 14),
        wide_lengths(256, 14),
        wide_lengths(256, 14),
        wide_lengths(40, 12),
    ];
    for _ in 0..groups {
        for lengths in &codes {
            bits.written_out(lengths);
        }
    }
    // The one pixel, each of its channels the shortest code.
    bits.push(0, 8);
    bits.bytes()
}

/// The lengths of a complete code over every symbol of an alphabet, so that
/// any of them can be written.
fn even_lengths(alphabet: usize) -> Vec<u32> {
    let long = alphabet.next_power_of_two().ilog2();
    let short = alphabet.next_power_of_two() - alphabet;
    (0..alphabet)
        .map(|symbol| if symbol < short { long - 1 } else { long })
        .collect()
}

/// A length or a distance code as the format writes it: a symbol, how many
/// bits follow it, and those bits.
fn prefixed(value: u32) -> (usize, u32, u32) {
    if value <= 4 {
        return (value as usize - 1, 0, 0);
    }
    let value = value - 1;
    let count = value.ilog2() - 1;
    let symbol = 2 * value.ilog2() + ((value >> count) & 1);
    (symbol as usize, count, value & ((1 << count) - 1))
}

/// The symbols of the first code of a set, which has the colour cache's too.
fn green_alphabet(cache_bits: Option<u32>) -> usize {
    280 + cache_bits.map_or(0, |bits| 1 << bits)
}

/// The pixels of a picture, written with the codes of `full_codes`.
impl Bits {
    /// Whether the picture has a colour cache, and of how many bits.
    pub fn cache_header(&mut self, cache_bits: Option<u32>) -> &mut Self {
        match cache_bits {
            Some(bits) => self.push(1, 1).push(bits, 4),
            None => self.push(0, 1),
        }
    }

    /// A set of codes that can write any symbol there is.
    pub fn full_codes(&mut self, cache_bits: Option<u32>) -> &mut Self {
        for alphabet in [green_alphabet(cache_bits), 256, 256, 256, 40] {
            self.written_out(&even_lengths(alphabet));
        }
        self
    }

    /// `symbol` in the code of `even_lengths`, the first bit of a code first.
    fn symbol(&mut self, alphabet: usize, symbol: usize) -> &mut Self {
        let long = alphabet.next_power_of_two().ilog2();
        let short = alphabet.next_power_of_two() - alphabet;
        let (code, length) = if symbol < short {
            (symbol, long - 1)
        } else {
            (short + symbol, long)
        };
        for bit in (0..length).rev() {
            self.push((code >> bit) as u32 & 1, 1);
        }
        self
    }

    pub fn literal(
        &mut self,
        cache_bits: Option<u32>,
        [red, green, blue, alpha]: [u8; 4],
    ) -> &mut Self {
        self.symbol(green_alphabet(cache_bits), green.into())
            .symbol(256, red.into())
            .symbol(256, blue.into())
            .symbol(256, alpha.into())
    }

    /// A back reference of `length` pixels.
    pub fn copy(&mut self, cache_bits: Option<u32>, length: u32, distance_code: u32) -> &mut Self {
        let (symbol, count, extra) = prefixed(length);
        self.symbol(green_alphabet(cache_bits), 256 + symbol)
            .push(extra, count);
        let (symbol, count, extra) = prefixed(distance_code);
        self.symbol(40, symbol).push(extra, count)
    }

    /// The pixel a slot of the colour cache holds.
    pub fn cached(&mut self, cache_bits: Option<u32>, slot: usize) -> &mut Self {
        self.symbol(green_alphabet(cache_bits), 280 + slot)
    }
}

/// As `grouped_stream`, with every set made of codes of two symbols.
pub fn paired_stream(groups: u32) -> Vec<u8> {
    let mut bits = Bits::default();
    bits.push(0, 1).push(0, 1).push(1, 1).push(0, 3);
    let last = (groups - 1).to_be_bytes();
    bits.push(0, 1).flat([last[2], last[3], 0, 0]);
    for _ in 0..groups {
        for _ in 0..5 {
            bits.paired(0, 1);
        }
    }
    // The one pixel, a bit for each of its channels.
    bits.push(0, 4);
    bits.bytes()
}

impl Bits {
    /// A code of two symbols named outright.
    fn paired(&mut self, first: u8, second: u8) -> &mut Self {
        self.push(1, 1)
            .push(1, 1)
            .push(1, 1)
            .push(first.into(), 8)
            .push(second.into(), 8)
    }
}

/// The `VP8L` chunk payload of a picture of `width` by `height`.
pub fn lossless_frame(width: u32, height: u32, stream: &[u8]) -> Vec<u8> {
    let mut bits = Bits::default();
    bits.push(0x2f, 8)
        .push(width - 1, 14)
        .push(height - 1, 14)
        .push(0, 4);
    [bits.bytes(), stream.to_vec()].concat()
}

/// As the `image` crate writes one: always lossless.
pub fn encoded(width: u32, height: u32) -> Vec<u8> {
    let picture = image::RgbaImage::from_fn(width, height, |column, row| {
        image::Rgba([column as u8, row as u8, 30, 40 + (column % 3) as u8])
    });
    let mut bytes = Vec::new();
    picture
        .write_to(&mut Cursor::new(&mut bytes), image::ImageFormat::WebP)
        .expect("encode");
    bytes
}
