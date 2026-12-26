// glitter-paths - polygon scan converter
//
// Copyright (c) 2008  M Joonas Pihlaja
// Copyright (c) 2007  David Turner
//
// Permission is hereby granted, free of charge, to any person
// obtaining a copy of this software and associated documentation
// files (the "Software"), to deal in the Software without
// restriction, including without limitation the rights to use,
// copy, modify, merge, publish, distribute, sublicense, and/or sell
// copies of the Software, and to permit persons to whom the
// Software is furnished to do so, subject to the following
// conditions:
//
// The above copyright notice and this permission notice shall be
// included in all copies or substantial portions of the Software.
//
// THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND,
// EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES
// OF MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND
// NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT
// HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY,
// WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING
// FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR
// OTHER DEALINGS IN THE SOFTWARE.
//
// Translated from C (cairo-tor-scan-converter.c) to Rust for Ubume.

//! The scan converter: per pixel row, either one analytic step when no edge starts, ends or
//! crosses another, or 15 sample rows at 256 positions per pixel.

use super::{BTreeMap, Edge};

const GRID_Y: i64 = 15;
const GRID_X: i64 = 256;
const INT_MAX: i64 = i32::MAX as i64;
const INT_MIN: i64 = i32::MIN as i64;

/// An edge's position as a whole part and a remainder over `dy`.
#[derive(Debug, Clone, Copy)]
struct ActiveEdge {
    ytop: i64,
    height_left: i64,
    dir: i64,
    cell: i64,
    x_quo: i64,
    x_rem: i64,
    step_quo: i64,
    step_rem: i64,
    full_quo: i64,
    full_rem: i64,
    dy: i64,
}

impl ActiveEdge {
    fn new(edge: &Edge, ymax: i64) -> Option<ActiveEdge> {
        let ytop = ((edge.top * GRID_Y + 128) >> 8).max(0);
        let ybottom = ((edge.bottom * GRID_Y + 128) >> 8).min(ymax);
        if ybottom <= ytop {
            return None;
        }
        let (p1, p2, dir) = if edge.p2.y > edge.p1.y {
            (edge.p1, edge.p2, edge.dir)
        } else {
            (edge.p2, edge.p1, -edge.dir)
        };
        let mut active = ActiveEdge {
            ytop,
            height_left: ybottom - ytop,
            dir,
            cell: p1.x,
            x_quo: p1.x,
            x_rem: 0,
            step_quo: 0,
            step_rem: 0,
            full_quo: 0,
            full_rem: 0,
            dy: 0,
        };
        if p2.x == p1.x {
            return Some(active);
        }
        let ex = (p2.x - p1.x) * GRID_X;
        let ey = (p2.y - p1.y) * GRID_Y * 512;
        active.step_quo = ex * 512 / ey;
        active.step_rem = ex * 512 % ey;
        // The position at the center of the first sample row.
        let tmp = (((2 * ytop + 1) << 8) - p1.y * GRID_Y * 2) * ex;
        active.x_quo = tmp / ey + p1.x;
        active.x_rem = tmp % ey;
        if active.x_rem < 0 {
            active.x_quo -= 1;
            active.x_rem += ey;
        } else if active.x_rem >= ey {
            active.x_quo += 1;
            active.x_rem -= ey;
        }
        if active.height_left >= GRID_Y {
            let full = ex * ((2 * GRID_Y) << 8);
            active.full_quo = full / ey;
            active.full_rem = full % ey;
        }
        active.cell = active.x_quo + i64::from(active.x_rem >= ey / 2);
        active.dy = ey;
        Some(active)
    }

    fn advance(&mut self, quo: i64, rem: i64) {
        if self.dy == 0 {
            return;
        }
        self.x_quo += quo;
        self.x_rem += rem;
        if self.x_rem < 0 {
            self.x_quo -= 1;
            self.x_rem += self.dy;
        } else if self.x_rem >= self.dy {
            self.x_quo += 1;
            self.x_rem -= self.dy;
        }
        self.cell = self.x_quo + i64::from(self.x_rem >= self.dy / 2);
    }

    fn step(&mut self) {
        self.advance(self.step_quo, self.step_rem);
    }

    fn full_step(&mut self) {
        self.advance(self.full_quo, self.full_rem);
    }
}

/// One row's per-pixel coverage accumulators, in 16-bit wrapping arithmetic.
#[derive(Default)]
struct Cells {
    cells: BTreeMap<i64, (i16, i16)>,
}

impl Cells {
    fn add(&mut self, x: i64, uncovered: i64, covered: i64) {
        let cell = self.cells.entry(x).or_insert((0, 0));
        cell.0 = cell.0.wrapping_add(uncovered as i16);
        cell.1 = cell.1.wrapping_add(covered as i16);
    }

    /// One sample row covering `x1..x2` (grid units).
    fn add_subspan(&mut self, x1: i64, x2: i64) {
        if x1 == x2 {
            return;
        }
        let (ix1, fx1) = (x1 >> 8, x1 & 255);
        let (ix2, fx2) = (x2 >> 8, x2 & 255);
        if ix1 != ix2 {
            self.add(ix1, 2 * fx1, 1);
            self.add(ix2, -2 * fx2, -1);
        } else {
            self.add(ix1, 2 * (fx1 - fx2), 0);
        }
    }

    /// The exact area an edge sweeps over a whole pixel row; advances the edge a row.
    fn render_edge(&mut self, edge: &mut ActiveEdge, sign: i64) {
        let (mut x1_quo, mut x1_rem) = (edge.x_quo, edge.x_rem);
        edge.full_step();
        let (mut x2_quo, mut x2_rem) = (edge.x_quo, edge.x_rem);
        if edge.dy != 0 {
            // From the sample position (half a sample row down) back to the pixel edge.
            let (half_quo, half_rem, dy) = (edge.step_quo / 2, edge.step_rem / 2, edge.dy);
            for (quo, rem) in [(&mut x1_quo, &mut x1_rem), (&mut x2_quo, &mut x2_rem)] {
                *quo -= half_quo;
                *rem -= half_rem;
                if *rem < 0 {
                    *quo -= 1;
                    *rem += dy;
                } else if *rem >= dy {
                    *quo += 1;
                    *rem -= dy;
                }
            }
        }
        let (mut ix1, mut fx1) = (x1_quo >> 8, x1_quo & 255);
        let (mut ix2, mut fx2) = (x2_quo >> 8, x2_quo & 255);
        if ix1 == ix2 {
            self.add(ix1, sign * (fx1 + fx2) * GRID_Y, sign * GRID_Y);
            return;
        }
        if ix2 < ix1 {
            std::mem::swap(&mut ix1, &mut ix2);
            std::mem::swap(&mut fx1, &mut fx2);
            std::mem::swap(&mut x1_quo, &mut x2_quo);
            std::mem::swap(&mut x1_rem, &mut x2_rem);
        }
        let dy = edge.dy;
        let dx = (x2_quo - x1_quo) * dy + (x2_rem - x1_rem);
        let tmp = ((ix1 + 1) * GRID_X * dy - (x1_quo * dy + x1_rem)) * GRID_Y;
        let mut y_quo = tmp / dx;
        let mut y_rem = tmp % dx;
        self.add(ix1, sign * y_quo * (GRID_X + fx1), sign * y_quo);
        let mut y_last = y_quo;
        if ix1 + 1 < ix2 {
            let full_quo = GRID_Y * GRID_X * dy / dx;
            let full_rem = GRID_Y * GRID_X * dy % dx;
            for ix in ix1 + 1..ix2 {
                y_quo += full_quo;
                y_rem += full_rem;
                if y_rem >= dx {
                    y_quo += 1;
                    y_rem -= dx;
                }
                self.add(
                    ix,
                    sign * (y_quo - y_last) * GRID_X,
                    sign * (y_quo - y_last),
                );
                y_last = y_quo;
            }
        }
        self.add(
            ix2,
            sign * (GRID_Y - y_last) * fx2,
            sign * (GRID_Y - y_last),
        );
    }
}

/// Merges two lists sorted by cell. On ties each run keeps going while it can, so equal
/// cells from the list being consumed come first.
fn merge_sorted(a: &[usize], b: &[usize], edges: &[ActiveEdge]) -> Vec<usize> {
    let cell = |index: usize| edges[index].cell;
    let mut out = Vec::with_capacity(a.len() + b.len());
    let (mut ia, mut ib) = (0, 0);
    let mut take_a = cell(a[0]) <= cell(b[0]);
    loop {
        if take_a {
            let x = cell(b[ib]);
            while ia < a.len() && cell(a[ia]) <= x {
                out.push(a[ia]);
                ia += 1;
            }
            if ia == a.len() {
                out.extend_from_slice(&b[ib..]);
                return out;
            }
        } else {
            let x = cell(a[ia]);
            while ib < b.len() && cell(b[ib]) <= x {
                out.push(b[ib]);
                ib += 1;
            }
            if ib == b.len() {
                out.extend_from_slice(&a[ia..]);
                return out;
            }
        }
        take_a = !take_a;
    }
}

/// Sorts the first `2^(level + 1)` items bottom-up; returns them and how many were used.
fn sort_edges(list: &[usize], level: u32, edges: &[ActiveEdge]) -> (Vec<usize>, usize) {
    if list.len() == 1 {
        return (list.to_vec(), 1);
    }
    let mut head = if edges[list[0]].cell <= edges[list[1]].cell {
        vec![list[0], list[1]]
    } else {
        vec![list[1], list[0]]
    };
    let mut used = 2;
    let mut sub_level = 0;
    while sub_level < level && used < list.len() {
        let (other, count) = sort_edges(&list[used..], sub_level, edges);
        used += count;
        head = merge_sorted(&head, &other, edges);
        sub_level += 1;
    }
    (head, used)
}

/// Adds newly started edges (in bucket order) to the active list.
fn merge_new(active: &[usize], new: &[usize], edges: &[ActiveEdge]) -> Vec<usize> {
    let (sorted, _) = sort_edges(new, u32::MAX, edges);
    if active.is_empty() {
        return sorted;
    }
    merge_sorted(active, &sorted, edges)
}

fn grid_area_to_alpha(area: i16) -> u8 {
    let area = i32::from(area);
    (((area + (area << 4) + 256) >> 9) & 0xff) as u8
}

/// Coverage (0–255) of the nonzero-winding fill of `polygon` on a `width`×`height`
/// canvas.
pub(super) fn rasterize(polygon: &[Edge], width: usize, height: usize) -> Vec<u8> {
    let (w, h) = (width as i64, height as i64);
    let mut out = vec![0u8; width * height];
    let mut edges: Vec<ActiveEdge> = Vec::new();
    let mut buckets: Vec<Vec<usize>> = vec![Vec::new(); height];
    for edge in polygon {
        if let Some(active) = ActiveEdge::new(edge, h * GRID_Y) {
            let row = (active.ytop / GRID_Y) as usize;
            edges.push(active);
            // Each bucket is a stack: the latest edge first.
            buckets[row].insert(0, edges.len() - 1);
        }
    }
    let mut active: Vec<usize> = Vec::new();
    let mut min_height: i64 = 0;
    let mut is_vertical = true;
    let mut i: i64 = 0;
    while i < h {
        let mut j = i + 1;
        let mut sub_buckets: Vec<Vec<usize>> = vec![Vec::new(); GRID_Y as usize];
        let mut max_suby = 0;
        for &index in &buckets[i as usize] {
            let edge = &edges[index];
            let suby = (edge.ytop - i * GRID_Y) as usize;
            sub_buckets[suby].insert(0, index);
            min_height = min_height.min(edge.height_left);
            is_vertical &= edge.dy == 0;
            max_suby = max_suby.max(suby);
        }
        let mut cells = Cells::default();
        let mut full = false;
        if max_suby == 0 {
            if !sub_buckets[0].is_empty() {
                active = merge_new(&active, &sub_buckets[0], &edges);
                sub_buckets[0].clear();
            }
            if active.is_empty() {
                min_height = INT_MAX;
                is_vertical = true;
                while j < h && buckets[j as usize].is_empty() {
                    j += 1;
                }
                i = j;
                continue;
            }
            full = can_do_full_row(&active, &edges, &mut min_height, &mut is_vertical);
        }
        if full {
            full_row(&mut active, &mut edges, &mut cells, &mut min_height);
            if is_vertical {
                while j < h && buckets[j as usize].is_empty() && min_height >= 2 * GRID_Y {
                    min_height -= GRID_Y;
                    j += 1;
                }
                if j != i + 1 {
                    let count = (j - (i + 1)) * GRID_Y;
                    let before = active.len();
                    active.retain(|&index| {
                        edges[index].height_left -= count;
                        edges[index].height_left != 0
                    });
                    if active.len() != before {
                        min_height = -1;
                    }
                }
            }
        } else {
            for bucket in &mut sub_buckets {
                if !bucket.is_empty() {
                    active = merge_new(&active, bucket, &edges);
                    bucket.clear();
                }
                sub_row(&mut active, &mut edges, &mut cells, &mut min_height);
            }
        }
        let row = blit(&cells, w);
        for y in i..j {
            let start = y as usize * width;
            out[start..start + width].copy_from_slice(&row);
        }
        min_height -= GRID_Y;
        i = j;
    }
    out
}

fn can_do_full_row(
    active: &[usize],
    edges: &[ActiveEdge],
    min_height: &mut i64,
    is_vertical: &mut bool,
) -> bool {
    if *min_height <= 0 {
        *min_height = active
            .iter()
            .map(|&index| edges[index].height_left)
            .fold(INT_MAX, i64::min);
        *is_vertical = active.iter().all(|&index| edges[index].dy == 0);
    }
    if *min_height < GRID_Y {
        return false;
    }
    let mut previous = INT_MIN;
    for &index in active {
        let edge = &edges[index];
        let cell = if edge.dy != 0 {
            let mut probe = *edge;
            probe.full_step();
            probe.cell
        } else {
            edge.cell
        };
        if cell < previous {
            return false;
        }
        previous = cell;
    }
    true
}

fn full_row(
    active: &mut Vec<usize>,
    edges: &mut [ActiveEdge],
    cells: &mut Cells,
    min_height: &mut i64,
) {
    let mut removed = Vec::new();
    let mut decrement = |edge: &mut ActiveEdge, index: usize, min_height: &mut i64| {
        edge.height_left -= GRID_Y;
        if edge.height_left == 0 {
            removed.push(index);
            *min_height = -1;
        }
    };
    let mut left = 0;
    while left < active.len() {
        let left_index = active[left];
        decrement(&mut edges[left_index], left_index, min_height);
        let mut winding = edges[left_index].dir;
        let mut right = left + 1;
        while let Some(&right_index) = active.get(right) {
            decrement(&mut edges[right_index], right_index, min_height);
            winding += edges[right_index].dir;
            let next_cell = active
                .get(right + 1)
                .map_or(INT_MAX, |&next| edges[next].cell);
            if winding == 0 && next_cell != edges[right_index].cell {
                break;
            }
            edges[right_index].full_step();
            right += 1;
        }
        cells.render_edge(&mut edges[left_index], 1);
        if let Some(&right_index) = active.get(right) {
            cells.render_edge(&mut edges[right_index], -1);
        }
        left = right + 1;
    }
    active.retain(|index| !removed.contains(index));
}

fn sub_row(
    active: &mut Vec<usize>,
    edges: &mut [ActiveEdge],
    cells: &mut Cells,
    min_height: &mut i64,
) {
    let visit = active.clone();
    let mut order = active.clone();
    let mut xstart = INT_MIN;
    let mut previous_x = INT_MIN;
    let mut winding = 0;
    for index in visit {
        let xend = edges[index].cell;
        let Some(position) = order.iter().position(|&other| other == index) else {
            continue;
        };
        let next = order.get(position + 1).copied();
        edges[index].height_left -= 1;
        if edges[index].height_left != 0 {
            edges[index].step();
            let cell = edges[index].cell;
            if cell < previous_x {
                order.remove(position);
                // Insertion sort, from the edge before the previous one backwards.
                let mut before = position as i64 - 2;
                while before >= 0 && cell < edges[order[before as usize]].cell {
                    before -= 1;
                }
                order.insert((before + 1) as usize, index);
            } else {
                previous_x = cell;
            }
            *min_height = -1;
        } else {
            order.remove(position);
        }
        winding += edges[index].dir;
        let next_cell = next.map_or(INT_MAX, |next| edges[next].cell);
        if winding == 0 {
            if next_cell != xend {
                cells.add_subspan(xstart, xend);
                xstart = INT_MIN;
            }
        } else if xstart == INT_MIN {
            xstart = xend;
        }
    }
    *active = order;
}

/// One row of coverage from the accumulated cells.
fn blit(cells: &Cells, width: i64) -> Vec<u8> {
    let mut row = vec![0u8; width as usize];
    let mut fill = |from: i64, to: i64, value: u8| {
        let (from, to) = (from.clamp(0, width) as usize, to.clamp(0, width) as usize);
        if from < to {
            row[from..to].fill(value);
        }
    };
    let mut cover: i16 = 0;
    let mut entries = cells.cells.iter().peekable();
    while let Some((_, &(_, covered))) = entries.next_if(|(x, _)| **x < 0) {
        cover = cover.wrapping_add(covered);
    }
    cover = cover.wrapping_mul((GRID_X * 2) as i16);
    let mut previous: i64 = 0;
    for (&x, &(uncovered, covered)) in entries {
        if x >= width {
            break;
        }
        if x > previous && cover != 0 {
            fill(previous, x, grid_area_to_alpha(cover));
        }
        cover = cover.wrapping_add(covered.wrapping_mul((GRID_X * 2) as i16));
        fill(x, x + 1, grid_area_to_alpha(cover.wrapping_sub(uncovered)));
        previous = x + 1;
    }
    if previous < width && cover != 0 {
        fill(previous, width, grid_area_to_alpha(cover));
    }
    row
}
