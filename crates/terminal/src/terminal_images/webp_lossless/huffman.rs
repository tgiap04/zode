//! The bits and the prefix codes of a lossless WebP bitstream.

/// The order the lengths of the code that writes code lengths come in.
const LENGTH_CODE_ORDER: [usize; 19] = [
    17, 18, 0, 1, 2, 3, 4, 5, 16, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15,
];
const MAX_CODE_LENGTH: usize = 15;
/// The most bits `image-webp` looks a code up by in one step.
const TABLE_BITS: usize = 10;

/// Bits from the lowest of each byte up.
pub struct BitReader<'a> {
    bytes: &'a [u8],
    position: usize,
}

impl<'a> BitReader<'a> {
    pub fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, position: 0 }
    }

    /// The next `count` bits, of at most 32; `None` past the end.
    pub fn read(&mut self, count: u32) -> Option<u32> {
        let mut value = 0;
        for index in 0..count {
            let byte = *self.bytes.get(self.position / 8)?;
            value |= u32::from((byte >> (self.position % 8)) & 1) << index;
            self.position += 1;
        }
        Some(value)
    }
}

pub enum Code {
    /// One symbol, which takes no bits.
    Single(u16),
    /// How many codes there are of each length, and their symbols in the
    /// order of the codes.
    Canonical {
        counts: [u16; MAX_CODE_LENGTH + 1],
        symbols: Vec<u16>,
    },
}

impl Code {
    /// Reads the description of a code over `alphabet` symbols.
    pub fn read(reader: &mut BitReader, alphabet: usize) -> Option<Self> {
        if reader.read(1)? == 1 {
            return Self::read_simple(reader, alphabet);
        }
        let mut length_lengths = [0; LENGTH_CODE_ORDER.len()];
        let written = usize::try_from(4 + reader.read(4)?).ok()?;
        for index in LENGTH_CODE_ORDER.into_iter().take(written) {
            *length_lengths.get_mut(index)? = u16::try_from(reader.read(3)?).ok()?;
        }
        let lengths = read_lengths(reader, &Self::from_lengths(&length_lengths)?, alphabet)?;
        Self::from_lengths(&lengths)
    }

    /// One or two symbols named outright.
    fn read_simple(reader: &mut BitReader, alphabet: usize) -> Option<Self> {
        let two = reader.read(1)? == 1;
        let first_bits = if reader.read(1)? == 1 { 8 } else { 1 };
        let symbol = |value: u32| {
            u16::try_from(value)
                .ok()
                .filter(|symbol| usize::from(*symbol) < alphabet)
        };
        let first = symbol(reader.read(first_bits)?)?;
        if !two {
            return Some(Self::Single(first));
        }
        let second = symbol(reader.read(8)?)?;
        // The first named has the code `0`, whichever is the smaller.
        let mut counts = [0; MAX_CODE_LENGTH + 1];
        counts[1] = 2;
        Some(Self::Canonical {
            counts,
            symbols: vec![first, second],
        })
    }

    /// The canonical code with these lengths, 0 for a symbol it leaves out.
    fn from_lengths(lengths: &[u16]) -> Option<Self> {
        let mut counts = [0u16; MAX_CODE_LENGTH + 1];
        let mut symbols = Vec::new();
        for (symbol, &length) in lengths.iter().enumerate() {
            if length != 0 {
                *counts.get_mut(usize::from(length))? += 1;
                symbols.push(u16::try_from(symbol).ok()?);
            }
        }
        if let [only] = symbols.as_slice() {
            return Some(Self::Single(*only));
        }
        // Every run of bits has to lead to one symbol, and only to one.
        let mut unused = 1i32;
        for &count in counts.iter().skip(1) {
            unused = unused * 2 - i32::from(count);
            if unused < 0 {
                return None;
            }
        }
        if unused != 0 {
            return None;
        }
        // Stable, so that symbols of one length stay in their own order.
        symbols.sort_by_key(|&symbol| lengths.get(usize::from(symbol)).copied());
        Some(Self::Canonical { counts, symbols })
    }

    /// What `image-webp` allocates for this code: a table of four bytes for
    /// each run of its first bits, and two nodes of sixteen bytes for each
    /// symbol whose code is longer than that. Two symbols named outright get
    /// three nodes (`HuffmanTree::build_two_node` in the `huffman.rs` of
    /// 0.2.4), which is counted for every code of two symbols so that none is
    /// counted low.
    pub fn table_bytes(&self) -> u64 {
        let Self::Canonical { counts, .. } = self else {
            return 0;
        };
        let longest = counts.iter().rposition(|&count| count != 0).unwrap_or(0);
        let long: u64 = counts
            .iter()
            .skip(TABLE_BITS + 1)
            .map(|&count| u64::from(count))
            .sum();
        let nodes = if longest == 1 { 3 } else { 2 * long };
        (4 << longest.min(TABLE_BITS)) + 16 * nodes
    }

    pub fn symbol(&self, reader: &mut BitReader) -> Option<u16> {
        match self {
            Self::Single(symbol) => Some(*symbol),
            Self::Canonical { counts, symbols } => {
                let (mut code, mut first, mut index) = (0u32, 0u32, 0u32);
                for &count in counts.iter().skip(1) {
                    code |= reader.read(1)?;
                    let count = u32::from(count);
                    if code - first < count {
                        let position = usize::try_from(index + (code - first)).ok()?;
                        return symbols.get(position).copied();
                    }
                    index += count;
                    first = (first + count) * 2;
                    code *= 2;
                }
                None
            }
        }
    }
}

/// The code lengths of `alphabet` symbols, written with `length_code`.
fn read_lengths(reader: &mut BitReader, length_code: &Code, alphabet: usize) -> Option<Vec<u16>> {
    let mut symbols_left = alphabet;
    if reader.read(1)? == 1 {
        let bits = 2 + 2 * reader.read(3)?;
        symbols_left = usize::try_from(reader.read(bits)?).ok()?.checked_add(2)?;
        if symbols_left > alphabet {
            return None;
        }
    }

    let mut lengths = vec![0; alphabet];
    let mut previous = 8;
    let mut symbol = 0;
    while symbol < alphabet && symbols_left > 0 {
        symbols_left -= 1;
        let value = length_code.symbol(reader)?;
        let (length, repeat) = match value {
            0..=15 => {
                if value != 0 {
                    previous = value;
                }
                (value, 1)
            }
            16 => (previous, 3 + reader.read(2)?),
            17 => (0, 3 + reader.read(3)?),
            18 => (0, 11 + reader.read(7)?),
            _ => return None,
        };
        let end = symbol + usize::try_from(repeat).ok()?;
        lengths.get_mut(symbol..end)?.fill(length);
        symbol = end;
    }
    Some(lengths)
}
