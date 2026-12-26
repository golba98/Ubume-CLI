// Translated to Rust for Ubume from node-sixel 0.16.0 and the parts of UPNG.js it includes.
//
// node-sixel: Copyright (c) 2019, Joerg Breitbart
// UPNG.js: MIT License, Copyright (c) 2017 Photopea
//
// Permission is hereby granted, free of charge, to any person obtaining a copy
// of this software and associated documentation files (the "Software"), to deal
// in the Software without restriction, including without limitation the rights
// to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
// copies of the Software, and to permit persons to whom the Software is
// furnished to do so, subject to the following conditions:
//
// The above copyright notice and this permission notice shall be included in
// all copies or substantial portions of the Software.
//
// THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
// IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
// FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
// AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
// LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
// OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN
// THE SOFTWARE.

//! The sixel encoder: a k-d tree palette of at most `max_colors`, nearest colors found in
//! 16×16×16 boxes, the error dithered to four neighbors, then six-pixel bands per color.

use super::RasterError;
use ubume_text::js;

/// `[r, g, b, a]` of a little-endian RGBA word.
fn channels(color: u32) -> [i64; 4] {
    [
        i64::from(color & 0xff),
        i64::from((color >> 8) & 0xff),
        i64::from((color >> 16) & 0xff),
        i64::from(color >> 24),
    ]
}

fn word(data: &[u8], index: usize) -> u32 {
    u32::from_le_bytes([
        data[index * 4],
        data[index * 4 + 1],
        data[index * 4 + 2],
        data[index * 4 + 3],
    ])
}

fn set_word(data: &mut [u8], index: usize, value: u32) {
    data[index * 4..index * 4 + 4].copy_from_slice(&value.to_le_bytes());
}

/// Sums of channel values (scaled to 0–1) and their products over a pixel range.
#[derive(Debug, Clone, Copy)]
struct Stats {
    r: [f64; 16],
    m: [f64; 4],
    n: i64,
}

/// A range's principal axis `e` (by power iteration), its eigenvalue `l`, the split
/// threshold and the mean color.
#[derive(Debug, Clone, Copy)]
struct Estimate {
    e: [f64; 4],
    l: f64,
    e_mq255: f64,
    rgba: u32,
}

/// A pixel range (byte offsets) of the k-d tree.
#[derive(Debug, Clone, Copy)]
struct Leaf {
    i0: i64,
    i1: i64,
    stats: Stats,
    estimate: Estimate,
}

fn stats(image: &[u8], i0: i64, i1: i64) -> Stats {
    let mut r = [0.0f64; 16];
    let mut m = [0.0f64; 4];
    let scale = 1.0 / 255.0;
    let mut index = i0;
    while index < i1 {
        let at = index as usize;
        let red = f64::from(image[at]) * scale;
        let green = f64::from(image[at + 1]) * scale;
        let blue = f64::from(image[at + 2]) * scale;
        let alpha = f64::from(image[at + 3]) * scale;
        m[0] += red;
        m[1] += green;
        m[2] += blue;
        m[3] += alpha;
        r[0] += red * red;
        r[1] += red * green;
        r[2] += red * blue;
        r[3] += red * alpha;
        r[5] += green * green;
        r[6] += green * blue;
        r[7] += green * alpha;
        r[10] += blue * blue;
        r[11] += blue * alpha;
        r[15] += alpha * alpha;
        index += 4;
    }
    r[4] = r[1];
    r[8] = r[2];
    r[9] = r[6];
    r[12] = r[3];
    r[13] = r[7];
    r[14] = r[11];
    Stats {
        r,
        m,
        n: (i1 - i0) >> 2,
    }
}

fn mult_vec(matrix: &[f64; 16], vector: &[f64; 4]) -> [f64; 4] {
    std::array::from_fn(|row| {
        matrix[row * 4] * vector[0]
            + matrix[row * 4 + 1] * vector[1]
            + matrix[row * 4 + 2] * vector[2]
            + matrix[row * 4 + 3] * vector[3]
    })
}

fn dot(x: &[f64; 4], y: &[f64; 4]) -> f64 {
    x[0] * y[0] + x[1] * y[1] + x[2] * y[2] + x[3] * y[3]
}

fn scaled(factor: f64, vector: &[f64; 4]) -> [f64; 4] {
    vector.map(|value| factor * value)
}

/// A channel mean rounded to a byte, as a 32-bit pattern.
fn rounded_channel(value: f64) -> u32 {
    js::round(value) as i32 as u32
}

fn estimate(stats: &Stats) -> Estimate {
    let (r, m, n) = (&stats.r, &stats.m, stats.n);
    let inverse_n = if n == 0 { 0.0 } else { 1.0 / n as f64 };
    let covariance: [f64; 16] =
        std::array::from_fn(|index| r[index] - m[index / 4] * m[index % 4] * inverse_n);
    let mut b = [0.5f64; 4];
    let mut mi = 0.0f64;
    if n != 0 {
        for iteration in 0..16 {
            b = mult_vec(&covariance, &b);
            let tmi = dot(&b, &b).sqrt();
            b = scaled(1.0 / tmi, &b);
            if iteration != 0 && (tmi - mi).abs() < 1e-9 {
                break;
            }
            mi = tmi;
        }
    }
    let q = m.map(|sum| sum * inverse_n);
    let e_mq255 = dot(&scaled(255.0, &q), &b);
    let rgba = (rounded_channel(255.0 * q[3]) << 24)
        | (rounded_channel(255.0 * q[2]) << 16)
        | (rounded_channel(255.0 * q[1]) << 8)
        | rounded_channel(255.0 * q[0]);
    Estimate {
        e: b,
        l: mi,
        e_mq255,
        rgba,
    }
}

/// The dot product of the pixel at byte offset `index` with `e`; NaN outside the image.
fn pixel_dot(image: &[u8], index: i64, e: &[f64; 4]) -> f64 {
    if index < 0 || index as usize + 3 >= image.len() {
        return f64::NAN;
    }
    let at = index as usize;
    f64::from(image[at]) * e[0]
        + f64::from(image[at + 1]) * e[1]
        + f64::from(image[at + 2]) * e[2]
        + f64::from(image[at + 3]) * e[3]
}

/// Partitions the pixels in `i0..i1` around the plane `e · p = threshold`; returns the
/// split offset.
fn split_pixels(image: &mut [u8], i0: i64, i1: i64, e: &[f64; 4], threshold: f64) -> i64 {
    let (mut low, mut high) = (i0, i1 - 4);
    while low < high {
        while pixel_dot(image, low, e) <= threshold {
            low += 4;
        }
        while pixel_dot(image, high, e) > threshold {
            high -= 4;
        }
        if low >= high {
            break;
        }
        let (a, b) = ((low >> 2) as usize, (high >> 2) as usize);
        let (first, second) = (word(image, a), word(image, b));
        set_word(image, a, second);
        set_word(image, b, first);
        low += 4;
        high -= 4;
    }
    while pixel_dot(image, low, e) > threshold {
        low -= 4;
    }
    low + 4
}

fn kd_tree(image: &mut [u8], max_colors: usize) -> Vec<Leaf> {
    let length = image.len() as i64;
    let root_stats = stats(image, 0, length);
    let mut leaves = vec![Leaf {
        i0: 0,
        i1: length,
        stats: root_stats,
        estimate: estimate(&root_stats),
    }];
    while leaves.len() < max_colors {
        let mut max_l = 0.0;
        let mut chosen = 0;
        for (index, leaf) in leaves.iter().enumerate() {
            if leaf.estimate.l > max_l {
                max_l = leaf.estimate.l;
                chosen = index;
            }
        }
        if max_l < 0.0001 {
            break;
        }
        let node = leaves[chosen];
        let split = split_pixels(
            image,
            node.i0,
            node.i1,
            &node.estimate.e,
            node.estimate.e_mq255,
        );
        if node.i0 >= split || node.i1 <= split {
            leaves[chosen].estimate.l = 0.0;
            continue;
        }
        let left_stats = stats(image, node.i0, split);
        let right_stats = Stats {
            r: std::array::from_fn(|index| node.stats.r[index] - left_stats.r[index]),
            m: std::array::from_fn(|index| node.stats.m[index] - left_stats.m[index]),
            n: node.stats.n - left_stats.n,
        };
        leaves[chosen] = Leaf {
            i0: node.i0,
            i1: split,
            stats: left_stats,
            estimate: estimate(&left_stats),
        };
        leaves.push(Leaf {
            i0: split,
            i1: node.i1,
            stats: right_stats,
            estimate: estimate(&right_stats),
        });
    }
    leaves.sort_by_key(|leaf| std::cmp::Reverse(leaf.stats.n));
    leaves
}

fn distance(a: [i64; 3], b: [i64; 3]) -> i64 {
    let (dr, dg, db) = (a[0] - b[0], a[1] - b[1], a[2] - b[2]);
    dr * dr + dg * dg + db * db
}

/// Nearest palette colors, searched among the candidates of the color's 16×16×16 box.
struct ColorMatcher {
    palette: Vec<[i64; 3]>,
    inner: Vec<Vec<usize>>,
    outer: Vec<Vec<usize>>,
}

impl ColorMatcher {
    fn new(palette: Vec<[i64; 3]>) -> ColorMatcher {
        let limit = 14 * 14 * 3;
        let limit2 = 42 * 42 * 3;
        let mut inner = Vec::with_capacity(4096);
        let mut outer = Vec::with_capacity(4096);
        for box_index in 0..4096i64 {
            let center = [
                ((box_index >> 8) << 4) + 8,
                (((box_index >> 4) & 15) << 4) + 8,
                ((box_index & 15) << 4) + 8,
            ];
            let mut min = (1i64 << 53) - 1;
            let mut nearest = None;
            let mut near = Vec::new();
            let mut far = Vec::new();
            for (index, color) in palette.iter().enumerate() {
                let d = distance(center, *color);
                if d < min {
                    min = d;
                    nearest = Some(index);
                }
                if d < limit {
                    near.push(index);
                } else if d < limit2 {
                    far.push(index);
                }
            }
            if near.is_empty() {
                near.extend(nearest);
            }
            inner.push(near);
            outer.push(far);
        }
        ColorMatcher {
            palette,
            inner,
            outer,
        }
    }

    fn nearest(&self, color: u32) -> Option<usize> {
        let [r, g, b, _] = channels(color);
        let rgb = [r, g, b];
        let box_index = (((r >> 4) << 8) | ((g >> 4) << 4) | (b >> 4)) as usize;
        let mut min = (1i64 << 53) - 1;
        let mut found = None;
        for &index in &self.inner[box_index] {
            let d = distance(rgb, self.palette[index]);
            if d == 0 {
                return Some(index);
            }
            if d < min {
                min = d;
                found = Some(index);
            }
        }
        // Far from the box center the outer candidates may be nearer.
        if distance(rgb, [(r & 0xf0) + 8, (g & 0xf0) + 8, (b & 0xf0) + 8]) > 192 {
            for &index in &self.outer[box_index] {
                let d = distance(rgb, self.palette[index]);
                if d < min {
                    min = d;
                    found = Some(index);
                }
            }
        }
        found
    }
}

fn clamp8(value: i64) -> u32 {
    value.clamp(0, 255) as u32
}

fn apply_error(value: u32, r: i64, g: i64, b: i64) -> u32 {
    let [red, green, blue, _] = channels(value);
    0xff00_0000 | (clamp8(blue + b) << 16) | (clamp8(green + g) << 8) | clamp8(red + r)
}

/// Palette indices of every pixel and the palette (RGBA words), dithering `data` in
/// place.
fn reduce(data: &mut [u8], width: usize, max_colors: usize) -> (Vec<u16>, Vec<u32>) {
    let mut copy = data.to_vec();
    let leaves = kd_tree(&mut copy, max_colors);
    let matcher = ColorMatcher::new(
        leaves
            .iter()
            .map(|leaf| {
                let [r, g, b, _] = channels(leaf.estimate.rgba);
                [r, g, b]
            })
            .collect(),
    );
    let length = data.len() / 4;
    let mut indices = vec![0u16; length];
    for (i, slot) in indices.iter_mut().enumerate() {
        let value = word(data, i);
        let [r, g, b, _] = channels(value);
        let Some(index) = matcher.nearest(value) else {
            continue;
        };
        *slot = index as u16;
        let [pr, pg, pb, _] = channels(leaves[index].estimate.rgba);
        let (er, eg, eb) = ((r - pr) >> 2, (g - pg) >> 2, (b - pb) >> 2);
        let mut spread = |target: usize, er: i64, eg: i64, eb: i64| {
            if target < length {
                let current = word(data, target);
                set_word(data, target, apply_error(current, er, eg, eb));
            }
        };
        spread(i + 1, er, eg, eb);
        spread(i + width, er, eg, eb);
        let (er, eg, eb) = (er >> 1, eg >> 1, eb >> 1);
        spread(i + width - 1, er, eg, eb);
        spread(i + width + 1, er, eg, eb);
    }
    (
        indices,
        leaves.iter().map(|leaf| leaf.estimate.rgba).collect(),
    )
}

/// A fixed-length integer array: reads outside it are absent, writes outside it are
/// dropped and stored values wrap to the element width.
struct Typed {
    values: Vec<i64>,
    bits: u32,
    signed: bool,
}

impl Typed {
    fn new(length: usize, bits: u32, signed: bool) -> Typed {
        Typed {
            values: vec![0; length],
            bits,
            signed,
        }
    }

    fn wrap(&self, value: i64) -> i64 {
        let modulus = 1i64 << self.bits;
        let unsigned = value.rem_euclid(modulus);
        if self.signed && unsigned >= modulus / 2 {
            unsigned - modulus
        } else {
            unsigned
        }
    }

    /// Fills `0..end`, clamped to the length.
    fn fill(&mut self, value: i64, end: usize) {
        let value = self.wrap(value);
        let end = end.min(self.values.len());
        self.values[..end].fill(value);
    }

    fn get(&self, index: usize) -> Option<i64> {
        self.values.get(index).copied()
    }

    /// An absent value stores as 0.
    fn set(&mut self, index: usize, value: Option<i64>) {
        let value = self.wrap(value.unwrap_or(0));
        if let Some(slot) = self.values.get_mut(index) {
            *slot = value;
        }
    }
}

/// One six-pixel column pattern, repeated; an absent pattern is the NUL character.
fn code_to_sixel(code: Option<i64>, repeat: Option<i64>) -> String {
    let character = code
        .and_then(|code| char::from_u32(((code + 63) & 0xffff) as u32))
        .unwrap_or('\0');
    match repeat {
        Some(count) if count > 3 => format!("!{count}{character}"),
        Some(3) => character.to_string().repeat(3),
        Some(2) => character.to_string().repeat(2),
        _ => character.to_string(),
    }
}

/// Per-color state of a band: the previous column's pattern, the current one, how many
/// columns repeat it and the color's slot.
struct BandBuffers {
    last: Typed,
    code: Typed,
    accu: Typed,
    slots: Typed,
}

fn process_band(
    indices: &[u16],
    start: usize,
    band_height: usize,
    width: usize,
    buffers: &mut BandBuffers,
) -> String {
    let BandBuffers {
        last,
        code,
        accu,
        slots,
    } = buffers;
    let length = last.values.len();
    last.fill(-1, length);
    code.fill(0, length);
    accu.fill(1, length);
    slots.fill(-1, length);
    let mut used: Vec<i64> = Vec::new();
    let mut targets: Vec<String> = Vec::new();
    for i in 0..width {
        code.fill(0, used.len());
        for row in 0..band_height {
            let idx = i64::from(indices[start + i + row * width]) + 1;
            let slot_index = idx as usize;
            if slots.get(slot_index) == Some(-1) {
                targets.push(String::new());
                if i != 0 {
                    // A color entering mid-band catches up with empty columns.
                    last.set(used.len(), Some(0));
                    accu.set(used.len(), Some(i as i64));
                }
                slots.set(slot_index, Some(used.len() as i64));
                used.push(idx);
            }
            if let Some(slot) = slots.get(slot_index)
                && slot >= 0
                && let Some(current) = code.get(slot as usize)
            {
                code.set(slot as usize, Some(current | (1 << row)));
            }
        }
        for (j, target) in targets.iter_mut().enumerate() {
            let (current, previous) = (code.get(j), last.get(j));
            if current == previous {
                if let Some(count) = accu.get(j) {
                    accu.set(j, Some(count + 1));
                }
            } else {
                if previous != Some(-1) {
                    target.push_str(&code_to_sixel(previous, accu.get(j)));
                }
                last.set(j, current);
                accu.set(j, Some(1));
            }
        }
    }
    for (j, target) in targets.iter_mut().enumerate() {
        if let Some(previous) = last.get(j)
            && previous != 0
        {
            target.push_str(&code_to_sixel(Some(previous), accu.get(j)));
        }
    }
    let mut result = String::new();
    for (index, target) in used.iter().zip(&targets) {
        if *index != 0 {
            result.push_str(&format!("#{}{target}$", index - 1));
        }
    }
    result
}

fn encode_indexed(
    indices: &[u16],
    width: usize,
    height: usize,
    palette: &[u32],
) -> Result<String, RasterError> {
    if indices.is_empty() || width == 0 || height == 0 {
        return Ok(String::new());
    }
    if width * height != indices.len() {
        return Err(RasterError::Failed("wrong geometry of data".to_string()));
    }
    if palette.is_empty() {
        return Err(RasterError::Failed("palette must not be empty".to_string()));
    }
    let mut with_zero: Vec<u32> = vec![0];
    let mut rgb: Vec<[i64; 3]> = Vec::new();
    for &color in palette {
        let [r, g, b, a] = channels(color);
        if a != 0 && !with_zero.contains(&color) {
            with_zero.push(color);
            rgb.push([r, g, b]);
        }
    }
    let mut out = format!("\"1;1;{width};{height}");
    let percent = |value: i64| js::number_to_string(js::round(value as f64 / 255.0 * 100.0));
    for (index, [r, g, b]) in rgb.iter().enumerate() {
        out.push_str(&format!(
            "#{index};2;{};{};{}",
            percent(*r),
            percent(*g),
            percent(*b)
        ));
    }
    let length = rgb.len() + 1;
    let mut buffers = BandBuffers {
        last: Typed::new(length, 8, true),
        code: Typed::new(length, 8, false),
        accu: Typed::new(length, 16, false),
        slots: Typed::new(length, 16, true),
    };
    let bands: Vec<String> = (0..height)
        .step_by(6)
        .map(|band| {
            process_band(
                indices,
                band * width,
                (height - band).min(6),
                width,
                &mut buffers,
            )
        })
        .collect();
    out.push_str(&bands.join("-\n"));
    Ok(out)
}

/// The full sixel escape for opaque RGBA `data` (dithered in place) with a palette of at
/// most `max_colors`.
pub(super) fn image_to_sixel(
    data: &mut [u8],
    width: usize,
    height: usize,
    max_colors: usize,
    background_select: u8,
) -> Result<String, RasterError> {
    let (indices, palette) = reduce(data, width, max_colors);
    let body = encode_indexed(&indices, width, height, &palette)?;
    Ok(format!("\x1bP0;{background_select};q{body}\x1b\\"))
}
