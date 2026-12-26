//! A baseline JPEG encoder with colour at half the resolution (4:2:0) and Huffman tables made
//! for the picture, as the reference's libjpeg writes it. The encoder of the `image` crate only
//! writes colour at full resolution, which changes both the pixels and which quality fits.

use std::f32::consts::PI;

use image::RgbImage;

/// The quantisation tables of the JPEG standard, row by row, which libjpeg scales by quality.
#[rustfmt::skip]
const TABLES: [[u8; 64]; 2] = [
    [
        16, 11, 10, 16,  24,  40,  51,  61,
        12, 12, 14, 19,  26,  58,  60,  55,
        14, 13, 16, 24,  40,  57,  69,  56,
        14, 17, 22, 29,  51,  87,  80,  62,
        18, 22, 37, 56,  68, 109, 103,  77,
        24, 35, 55, 64,  81, 104, 113,  92,
        49, 64, 78, 87, 103, 121, 120, 101,
        72, 92, 95, 98, 112, 100, 103,  99,
    ],
    [
        17, 18, 24, 47, 99, 99, 99, 99,
        18, 21, 26, 66, 99, 99, 99, 99,
        24, 26, 56, 99, 99, 99, 99, 99,
        47, 66, 99, 99, 99, 99, 99, 99,
        99, 99, 99, 99, 99, 99, 99, 99,
        99, 99, 99, 99, 99, 99, 99, 99,
        99, 99, 99, 99, 99, 99, 99, 99,
        99, 99, 99, 99, 99, 99, 99, 99,
    ],
];

/// One Huffman coded symbol and the bits that follow it.
struct Token {
    table: usize,
    symbol: u8,
    bits: u16,
    length: u8,
}

struct Plane {
    width: usize,
    height: usize,
    samples: Vec<u8>,
}

impl Plane {
    /// A position past the edge repeats the last sample.
    fn at(&self, x: usize, y: usize) -> u8 {
        self.samples[y.min(self.height - 1) * self.width + x.min(self.width - 1)]
    }
}

/// Luma, and the two colour planes at half the size, averaged with libjpeg's alternating
/// rounding.
fn planes(image: &RgbImage) -> [Plane; 3] {
    let (width, height) = (image.width() as usize, image.height() as usize);
    let mut full: [Plane; 3] = std::array::from_fn(|_| Plane {
        width,
        height,
        samples: Vec::with_capacity(width * height),
    });
    for pixel in image.pixels() {
        let [r, g, b] = pixel.0.map(f32::from);
        let values = [
            0.299 * r + 0.587 * g + 0.114 * b,
            -0.168_736 * r - 0.331_264 * g + 0.5 * b + 128.0,
            0.5 * r - 0.418_688 * g - 0.081_312 * b + 128.0,
        ];
        for (plane, value) in full.iter_mut().zip(values) {
            plane.samples.push(value.round().clamp(0.0, 255.0) as u8);
        }
    }
    let half = |plane: &Plane| {
        let (width, height) = (width.div_ceil(2), height.div_ceil(2));
        let mut samples = Vec::with_capacity(width * height);
        for y in 0..height {
            for x in 0..width {
                let sum: u16 = [(0, 0), (1, 0), (0, 1), (1, 1)]
                    .iter()
                    .map(|(dx, dy)| u16::from(plane.at(2 * x + dx, 2 * y + dy)))
                    .sum();
                samples.push(((sum + 1 + (x % 2) as u16) / 4) as u8);
            }
        }
        Plane {
            width,
            height,
            samples,
        }
    };
    let [luma, blue, red] = full;
    let (blue, red) = (half(&blue), half(&red));
    [luma, blue, red]
}

/// The order in which the coefficients of a block are written: along the diagonals.
fn zigzag() -> [usize; 64] {
    let mut order: [usize; 64] = std::array::from_fn(|index| index);
    order.sort_by_key(|&index| {
        let (row, column) = (index / 8, index % 8);
        let diagonal = row + column;
        (diagonal, if diagonal % 2 == 0 { column } else { row })
    });
    order
}

/// The number of bits of a value, and those bits as JPEG writes them.
fn magnitude(value: i32) -> (u8, u16) {
    let length = (32 - value.unsigned_abs().leading_zeros()) as u8;
    let bits = if value < 0 { value - 1 } else { value };
    (length, (bits & ((1 << length) - 1)) as u16)
}

struct Coder {
    order: [usize; 64],
    cosines: [[f32; 8]; 8],
    quant: [[u8; 64]; 2],
    tokens: Vec<Token>,
}

impl Coder {
    fn new(quality: u8) -> Coder {
        let quality = i32::from(quality.clamp(1, 100));
        let scale = if quality < 50 {
            5000 / quality
        } else {
            200 - 2 * quality
        };
        Coder {
            order: zigzag(),
            cosines: std::array::from_fn(|u| {
                let norm = if u == 0 { 0.125f32.sqrt() } else { 0.5 };
                std::array::from_fn(|x| norm * (((2 * x + 1) * u) as f32 * PI / 16.0).cos())
            }),
            quant: TABLES.map(|table| {
                table.map(|base| ((i32::from(base) * scale + 50) / 100).clamp(1, 255) as u8)
            }),
            tokens: Vec::new(),
        }
    }

    /// The transform and quantisation of the block at `left`, `top`, as symbols. `kind` is 0
    /// for luma and 1 for colour.
    fn block(&mut self, plane: &Plane, left: usize, top: usize, kind: usize, last: &mut i32) {
        let mut rows = [[0.0f32; 8]; 8];
        for (y, row) in rows.iter_mut().enumerate() {
            let samples: [f32; 8] =
                std::array::from_fn(|x| f32::from(plane.at(left + x, top + y)) - 128.0);
            *row = self
                .cosines
                .map(|cosine| cosine.iter().zip(samples).map(|(c, s)| c * s).sum());
        }
        let coefficient = |index: usize| {
            let (v, u) = (index / 8, index % 8);
            let value: f32 = (0..8).map(|y| self.cosines[v][y] * rows[y][u]).sum();
            (value / f32::from(self.quant[kind][index])).round() as i32
        };
        let values = self.order.map(coefficient);
        let (length, bits) = magnitude(values[0] - *last);
        *last = values[0];
        self.tokens.push(Token {
            table: kind * 2,
            symbol: length,
            bits,
            length,
        });
        let mut zeros = 0u8;
        let table = kind * 2 + 1;
        for &value in &values[1..] {
            if value == 0 {
                zeros += 1;
                continue;
            }
            while zeros > 15 {
                self.tokens.push(Token {
                    table,
                    symbol: 0xf0,
                    bits: 0,
                    length: 0,
                });
                zeros -= 16;
            }
            let (length, bits) = magnitude(value);
            self.tokens.push(Token {
                table,
                symbol: (zeros << 4) | length,
                bits,
                length,
            });
            zeros = 0;
        }
        if zeros > 0 {
            self.tokens.push(Token {
                table,
                symbol: 0,
                bits: 0,
                length: 0,
            });
        }
    }
}

/// A Huffman table: how many codes there are of each length from 1 to 16, the symbols in the
/// order of their codes, and the code and length of each symbol.
struct Huffman {
    counts: [u8; 16],
    symbols: Vec<u8>,
    codes: [(u16, u8); 256],
}

/// The table made from how often each symbol occurs, as section K.2 of the standard and
/// libjpeg make it: no code longer than 16 bits and none made of ones only.
fn huffman(mut frequencies: [u32; 257]) -> Huffman {
    frequencies[256] = 1;
    let mut size = [0usize; 257];
    let mut next = [None::<usize>; 257];
    loop {
        // The least frequent, the larger symbol first among equals.
        let least = |skip: Option<usize>| {
            (0..257)
                .filter(|&one| frequencies[one] > 0 && Some(one) != skip)
                .min_by_key(|&one| (frequencies[one], 256 - one))
        };
        let Some(mut one) = least(None) else { break };
        let Some(mut other) = least(Some(one)) else {
            break;
        };
        frequencies[one] += frequencies[other];
        frequencies[other] = 0;
        size[one] += 1;
        while let Some(following) = next[one] {
            one = following;
            size[one] += 1;
        }
        next[one] = Some(other);
        size[other] += 1;
        while let Some(following) = next[other] {
            other = following;
            size[other] += 1;
        }
    }
    let mut counts = [0u32; 258];
    for &length in size.iter().filter(|length| **length > 0) {
        counts[length] += 1;
    }
    for length in (17..258).rev() {
        while counts[length] > 0 {
            let mut shorter = length - 2;
            while counts[shorter] == 0 {
                shorter -= 1;
            }
            counts[length] -= 2;
            counts[length - 1] += 1;
            counts[shorter + 1] += 2;
            counts[shorter] -= 1;
        }
    }
    // The code of the symbol that was only reserved goes.
    if let Some(longest) = (1..17).rev().find(|&length| counts[length] > 0) {
        counts[longest] -= 1;
    }
    let mut symbols: Vec<u8> = (0..=255u8)
        .filter(|&symbol| size[usize::from(symbol)] > 0)
        .collect();
    symbols.sort_by_key(|&symbol| size[usize::from(symbol)]);
    let mut codes = [(0, 0); 256];
    let mut code = 0u32;
    let mut ordered = symbols.iter();
    for length in 1..17u8 {
        for _ in 0..counts[usize::from(length)] {
            if let Some(&symbol) = ordered.next() {
                codes[usize::from(symbol)] = (code as u16, length);
            }
            code += 1;
        }
        code <<= 1;
    }
    Huffman {
        counts: std::array::from_fn(|index| counts[index + 1] as u8),
        symbols,
        codes,
    }
}

/// Writes bits, with a zero after every byte of ones so that it is not read as a marker.
struct Bits {
    out: Vec<u8>,
    held: u32,
    count: u8,
}

impl Bits {
    fn put(&mut self, bits: u16, length: u8) {
        self.held = (self.held << length) | u32::from(bits);
        self.count += length;
        while self.count >= 8 {
            self.count -= 8;
            let byte = (self.held >> self.count) as u8;
            self.out.push(byte);
            if byte == 0xff {
                self.out.push(0);
            }
        }
        self.held &= (1 << self.count) - 1;
    }
}

fn segment(out: &mut Vec<u8>, marker: u8, body: &[u8]) {
    out.extend([0xff, marker]);
    out.extend((body.len() as u16 + 2).to_be_bytes());
    out.extend_from_slice(body);
}

/// `image` as a JPEG of `quality`. `None` when it is too large for the format.
pub(super) fn encode(image: &RgbImage, quality: u8) -> Option<Vec<u8>> {
    let width = u16::try_from(image.width()).ok()?;
    let height = u16::try_from(image.height()).ok()?;
    if width == 0 || height == 0 {
        return None;
    }
    let [luma, blue, red] = planes(image);
    let mut coder = Coder::new(quality);
    let mut last = [0; 3];
    for top in (0..usize::from(height)).step_by(16) {
        for left in (0..usize::from(width)).step_by(16) {
            for (dx, dy) in [(0, 0), (8, 0), (0, 8), (8, 8)] {
                coder.block(&luma, left + dx, top + dy, 0, &mut last[0]);
            }
            coder.block(&blue, left / 2, top / 2, 1, &mut last[1]);
            coder.block(&red, left / 2, top / 2, 1, &mut last[2]);
        }
    }
    let tables: [Huffman; 4] = std::array::from_fn(|table| {
        let mut frequencies = [0; 257];
        for token in coder.tokens.iter().filter(|token| token.table == table) {
            frequencies[usize::from(token.symbol)] += 1;
        }
        huffman(frequencies)
    });

    let mut out = vec![0xff, 0xd8];
    segment(&mut out, 0xe0, b"JFIF\0\x01\x01\0\0\x01\0\x01\0\0");
    for (index, table) in coder.quant.iter().enumerate() {
        let mut body = vec![index as u8];
        body.extend(coder.order.map(|at| table[at]));
        segment(&mut out, 0xdb, &body);
    }
    let mut frame = vec![8];
    frame.extend(height.to_be_bytes());
    frame.extend(width.to_be_bytes());
    // Three components: luma sampled twice as finely in both directions.
    frame.extend([3, 1, 0x22, 0, 2, 0x11, 1, 3, 0x11, 1]);
    segment(&mut out, 0xc0, &frame);
    for (table, class) in tables.iter().zip([0x00, 0x10, 0x01, 0x11]) {
        let mut body = vec![class];
        body.extend(table.counts);
        body.extend(&table.symbols);
        segment(&mut out, 0xc4, &body);
    }
    segment(&mut out, 0xda, &[3, 1, 0x00, 2, 0x11, 3, 0x11, 0, 63, 0]);

    let mut bits = Bits {
        out,
        held: 0,
        count: 0,
    };
    for token in &coder.tokens {
        let (code, length) = tables[token.table].codes[usize::from(token.symbol)];
        bits.put(code, length);
        bits.put(token.bits, token.length);
    }
    // The last byte is filled with ones.
    let rest = (8 - bits.count) % 8;
    bits.put((1 << rest) - 1, rest);
    bits.out.extend([0xff, 0xd9]);
    Some(bits.out)
}
