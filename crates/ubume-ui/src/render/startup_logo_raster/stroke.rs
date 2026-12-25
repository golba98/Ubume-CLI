// cairo - a vector graphics library with display and print output
//
// Copyright © 2002 University of Southern California
// Copyright © 2011 Intel Corporation
//
// This library is free software; you can redistribute it and/or
// modify it either under the terms of the GNU Lesser General Public
// License version 2.1 as published by the Free Software Foundation
// (the "LGPL") or, at your option, under the terms of the Mozilla
// Public License Version 1.1 (the "MPL"). If you do not alter this
// notice, a recipient may use your version of this file under either
// the MPL or the LGPL.
//
// You should have received a copy of the LGPL along with this library
// in the file COPYING-LGPL-2.1; if not, write to the Free Software
// Foundation, Inc., 51 Franklin Street, Suite 500, Boston, MA 02110-1335, USA
// You should have received a copy of the MPL along with this library
// in the file COPYING-MPL-1.1
//
// The contents of this file are subject to the Mozilla Public License
// Version 1.1 (the "License"); you may not use this file except in
// compliance with the License. You may obtain a copy of the License at
// http://www.mozilla.org/MPL/
//
// This software is distributed on an "AS IS" basis, WITHOUT WARRANTY
// OF ANY KIND, either express or implied. See the LGPL or the MPL for
// the specific language governing rights and limitations.
//
// The Original Code is the cairo graphics library.
//
// The Initial Developer of the Original Code is University of Southern
// California.
//
// Contributor(s):
//	Carl D. Worth <cworth@cworth.org>
//	Chris Wilson <chris@chris-wilson.co.uk>
//
// Changes: in December 2026 the parts of cairo-path-stroke-polygon.c, cairo-slope.c and
// cairo-polygon.c that stroke straight lines with square caps and miter joins were translated
// from C to Rust for Ubume. This file alone is under the licenses above, not the project's.

//! The polygon stroker.

use super::{Edge, Limits, Matrix, Point};

/// Rounds to the nearest 1/256, ties to even.
fn fixed(value: f64) -> i64 {
    (value * 256.0).round_ties_even() as i64
}

fn to_double(value: i64) -> f64 {
    value as f64 / 256.0
}

/// `hypot`, correctly rounded: the sum of squares is carried in double-double precision
/// and the square root corrected once.
fn hypot(x: f64, y: f64) -> f64 {
    let (x, y) = (x.abs(), y.abs());
    if x == 0.0 {
        return y;
    }
    if y == 0.0 {
        return x;
    }
    let high_x = x * x;
    let low_x = x.mul_add(x, -high_x);
    let high_y = y * y;
    let low_y = y.mul_add(y, -high_y);
    let sum = high_x + high_y;
    let rounding = sum - high_x;
    let error = (high_x - (sum - rounding)) + (high_y - rounding);
    let low = error + low_x + low_y;
    let root = sum.sqrt();
    let residual = (-root).mul_add(root, sum) + low;
    root + residual / (2.0 * root)
}

fn normalize(dx: f64, dy: f64) -> (f64, f64) {
    if dx == 0.0 {
        (0.0, if dy > 0.0 { 1.0 } else { -1.0 })
    } else if dy == 0.0 {
        (if dx > 0.0 { 1.0 } else { -1.0 }, 0.0)
    } else {
        let magnitude = hypot(dx, dy);
        (dx / magnitude, dy / magnitude)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Slope {
    dx: i64,
    dy: i64,
}

/// Orders two slopes by angle; zero vectors compare equal and above every other vector,
/// opposite vectors by their direction.
fn slope_compare(a: Slope, b: Slope) -> i64 {
    let left = a.dy * b.dx;
    let right = b.dy * a.dx;
    if left != right {
        return if left < right { -1 } else { 1 };
    }
    let a_zero = a.dx == 0 && a.dy == 0;
    let b_zero = b.dx == 0 && b.dy == 0;
    if a_zero && b_zero {
        return 0;
    }
    if a_zero {
        return 1;
    }
    if b_zero {
        return -1;
    }
    if (a.dx ^ b.dx) < 0 || (a.dy ^ b.dy) < 0 {
        return if a.dx > 0 || (a.dx == 0 && a.dy > 0) {
            -1
        } else {
            1
        };
    }
    0
}

/// The sign of the cross product, its multiply and subtract fused.
fn cross_sign(dx1: f64, dy1: f64, dx2: f64, dy2: f64) -> i64 {
    let value = dx1.mul_add(dy2, -(dx2 * dy1));
    if value > 0.0 {
        1
    } else if value < 0.0 {
        -1
    } else {
        0
    }
}

/// One end of a stroke segment: the path point and the points half a line width to
/// each side.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Face {
    ccw: Point,
    point: Point,
    cw: Point,
    user_vector: (f64, f64),
    device_slope: (f64, f64),
    device_vector: Slope,
}

struct Stroker {
    ctm: Matrix,
    inverse: Option<Matrix>,
    half_width: f64,
    miter_limit: f64,
    cw: Vec<Point>,
    ccw: Vec<Point>,
}

impl Stroker {
    fn face(&self, point: Point, slope: Slope) -> Face {
        let (mut slope_x, mut slope_y) = normalize(to_double(slope.dx), to_double(slope.dy));
        let device_slope = (slope_x, slope_y);
        let (face_x, face_y) = match self.inverse {
            None => (-slope_y * self.half_width, slope_x * self.half_width),
            Some(inverse) => {
                // Perpendicular in user space, then back to device space.
                (slope_x, slope_y) = normalize(inverse.xx * slope_x, inverse.yy * slope_y);
                let (x, y) = (-slope_y * self.half_width, slope_x * self.half_width);
                (self.ctm.xx * x, self.ctm.yy * y)
            }
        };
        let offset = Point {
            x: fixed(face_x),
            y: fixed(face_y),
        };
        Face {
            ccw: Point {
                x: point.x + offset.x,
                y: point.y + offset.y,
            },
            point,
            cw: Point {
                x: point.x - offset.x,
                y: point.y - offset.y,
            },
            user_vector: (slope_x, slope_y),
            device_slope,
            device_vector: slope,
        }
    }

    fn outer_join(&mut self, incoming: &Face, outgoing: &Face, clockwise: bool) {
        if incoming.cw == outgoing.cw && incoming.ccw == outgoing.ccw {
            return;
        }
        let (in_point, out_point) = if clockwise {
            (incoming.cw, outgoing.cw)
        } else {
            (incoming.ccw, outgoing.ccw)
        };
        let in_dot_out = incoming.device_slope.0.mul_add(
            outgoing.device_slope.0,
            incoming.device_slope.1 * outgoing.device_slope.1,
        );
        let limit = self.miter_limit;
        if 2.0 <= limit * limit * (1.0 + in_dot_out) {
            let (x1, y1) = (to_double(in_point.x), to_double(in_point.y));
            let (dx1, dy1) = incoming.device_slope;
            let (x2, y2) = (to_double(out_point.x), to_double(out_point.y));
            let (dx2, dy2) = outgoing.device_slope;
            // The intersection of the two outer edges.
            let numerator =
                (y1 * dx1).mul_add(dy2, ((x2 - x1) * dy1).mul_add(dy2, -(y2 * dx2 * dy1)));
            let my = numerator / dx1.mul_add(dy2, -(dx2 * dy1));
            let mx = if dy1.abs() >= dy2.abs() {
                (my - y1) * dx1 / dy1 + x1
            } else {
                (my - y2) * dx2 / dy2 + x2
            };
            // Nearly parallel edges can put the intersection outside the faces; that
            // join is beveled.
            let (ix, iy) = (to_double(incoming.point.x), to_double(incoming.point.y));
            let (mdx, mdy) = (mx - ix, my - iy);
            if cross_sign(x1 - ix, y1 - iy, mdx, mdy) != cross_sign(x2 - ix, y2 - iy, mdx, mdy) {
                let miter = Point {
                    x: fixed(mx),
                    y: fixed(my),
                };
                let outer = if clockwise {
                    &mut self.cw
                } else {
                    &mut self.ccw
                };
                if let Some(last) = outer.last_mut() {
                    *last = miter;
                }
                return;
            }
        }
        if clockwise {
            self.cw.push(out_point);
        } else {
            self.ccw.push(out_point);
        }
    }

    fn inner_join(&mut self, incoming: &Face, outgoing: &Face, clockwise: bool) {
        let (inner, out_point) = if clockwise {
            (&mut self.ccw, outgoing.ccw)
        } else {
            (&mut self.cw, outgoing.cw)
        };
        inner.push(incoming.point);
        inner.push(out_point);
    }

    /// A square cap: the face pushed out by half a line width along the stroke.
    fn add_cap(&self, face: &Face, contour: &mut Vec<Point>) {
        let x = face.user_vector.0 * self.half_width;
        let y = face.user_vector.1 * self.half_width;
        let vector = Point {
            x: fixed(self.ctm.xx * x),
            y: fixed(self.ctm.yy * y),
        };
        contour.push(Point {
            x: face.ccw.x + vector.x,
            y: face.ccw.y + vector.y,
        });
        contour.push(Point {
            x: face.cw.x + vector.x,
            y: face.cw.y + vector.y,
        });
        contour.push(face.cw);
    }
}

/// `a × b / c`, truncated.
fn mul_div(a: i64, b: i64, c: i64) -> i64 {
    (a * b) / c
}

fn y_for_x(p1: Point, p2: Point, x: i64) -> i64 {
    if x == p1.x {
        return p1.y;
    }
    if x == p2.x {
        return p2.y;
    }
    let dx = p2.x - p1.x;
    if dx == 0 {
        p1.y
    } else {
        p1.y + mul_div(x - p1.x, p2.y - p1.y, dx)
    }
}

fn x_for_y(p1: Point, p2: Point, y: i64) -> i64 {
    if y == p1.y {
        return p1.x;
    }
    if y == p2.y {
        return p2.x;
    }
    let dy = p2.y - p1.y;
    if dy == 0 {
        p1.x
    } else {
        p1.x + mul_div(y - p1.y, p2.x - p1.x, dy)
    }
}

/// Collects polygon edges clipped to the limit box. Where an edge leaves the box at a
/// side, the side itself replaces it, which keeps the winding numbers inside the box.
struct Polygon {
    limits: Limits,
    edges: Vec<Edge>,
}

impl Polygon {
    fn push(&mut self, p1: Point, p2: Point, top: i64, bottom: i64, dir: i64) {
        self.edges.push(Edge {
            p1,
            p2,
            top,
            bottom,
            dir,
        });
    }

    fn add_edge(&mut self, a: Point, b: Point, dir: i64) {
        if a.y == b.y {
            return;
        }
        let (p1, p2, dir) = if a.y > b.y { (b, a, -dir) } else { (a, b, dir) };
        if p2.y <= self.limits.y1 || p1.y >= self.limits.y2 {
            return;
        }
        self.add_clipped(p1, p2, dir);
    }

    fn add_clipped(&mut self, p1: Point, p2: Point, dir: i64) {
        let limits = self.limits;
        let top_left = Point {
            x: limits.x1,
            y: limits.y1,
        };
        let bottom_right = Point {
            x: limits.x2,
            y: limits.y2,
        };
        let bottom_left = Point {
            x: limits.x1,
            y: limits.y2,
        };
        let top_right = Point {
            x: limits.x2,
            y: limits.y1,
        };
        let mut top_y = p1.y.max(limits.y1);
        let mut bottom_y = p2.y.min(limits.y2);
        let left = p1.x.min(p2.x);
        let right = p1.x.max(p2.x);
        if limits.x1 <= left && right <= limits.x2 {
            self.push(p1, p2, top_y, bottom_y, dir);
            return;
        }
        if right <= limits.x1 {
            self.push(top_left, bottom_left, top_y, bottom_y, dir);
            return;
        }
        if limits.x2 <= left {
            self.push(top_right, bottom_right, top_y, bottom_y, dir);
            return;
        }
        if (p1.x <= p2.x) == (p1.y <= p2.y) {
            let mut left_y = if left >= limits.x1 {
                top_y
            } else {
                let y = y_for_x(p1, p2, limits.x1);
                if x_for_y(p1, p2, y) < limits.x1 {
                    y + 1
                } else {
                    y
                }
            };
            left_y = left_y.min(bottom_y);
            if top_y < left_y {
                self.push(top_left, bottom_left, top_y, left_y, dir);
                top_y = left_y;
            }
            let mut right_y = if right <= limits.x2 {
                bottom_y
            } else {
                let y = y_for_x(p1, p2, limits.x2);
                if x_for_y(p1, p2, y) > limits.x2 {
                    y - 1
                } else {
                    y
                }
            };
            right_y = right_y.max(top_y);
            if bottom_y > right_y {
                self.push(top_right, bottom_right, right_y, bottom_y, dir);
                bottom_y = right_y;
            }
        } else {
            let mut right_y = if right <= limits.x2 {
                top_y
            } else {
                let y = y_for_x(p1, p2, limits.x2);
                if x_for_y(p1, p2, y) > limits.x2 {
                    y + 1
                } else {
                    y
                }
            };
            right_y = right_y.min(bottom_y);
            if top_y < right_y {
                self.push(top_right, bottom_right, top_y, right_y, dir);
                top_y = right_y;
            }
            let mut left_y = if left >= limits.x1 {
                bottom_y
            } else {
                let y = y_for_x(p1, p2, limits.x1);
                if x_for_y(p1, p2, y) < limits.x1 {
                    y - 1
                } else {
                    y
                }
            };
            left_y = left_y.max(top_y);
            if bottom_y > left_y {
                self.push(top_left, bottom_left, left_y, bottom_y, dir);
                bottom_y = left_y;
            }
        }
        if top_y != bottom_y {
            self.push(p1, p2, top_y, bottom_y, dir);
        }
    }

    /// The edges of an open chain of points, each in the chain's direction.
    fn add_contour(&mut self, contour: &[Point], dir: i64) {
        if contour.len() <= 1 {
            return;
        }
        let mut previous = contour[0];
        for &point in contour {
            self.add_edge(previous, point, dir);
            previous = point;
        }
    }
}

/// The polygon outlining a polyline stroked `2 × half_width` wide (user units) under
/// `ctm`, with square caps and miter joins (limit 4).
pub(super) fn stroke_polyline(
    points: &[(f64, f64)],
    ctm: &Matrix,
    half_width: f64,
    limits: Limits,
) -> Vec<Edge> {
    let inverse = Matrix {
        xx: 1.0 / ctm.xx,
        yy: 1.0 / ctm.yy,
        x0: -ctm.x0 / ctm.xx,
        y0: -ctm.y0 / ctm.yy,
    };
    let identity = inverse.xx == 1.0 && inverse.yy == 1.0 && inverse.x0 == 0.0 && inverse.y0 == 0.0;
    let mut stroker = Stroker {
        ctm: *ctm,
        inverse: (!identity).then_some(inverse),
        half_width,
        miter_limit: 4.0,
        cw: Vec::new(),
        ccw: Vec::new(),
    };
    let device: Vec<Point> = points
        .iter()
        .map(|&(x, y)| Point {
            x: fixed(ctm.xx * x + ctm.x0),
            y: fixed(ctm.yy * y + ctm.y0),
        })
        .collect();
    let Some(&first_point) = device.first() else {
        return Vec::new();
    };
    let mut current_point = first_point;
    let mut current: Option<Face> = None;
    let mut first: Option<Face> = None;
    for &point in &device[1..] {
        if point == current_point {
            continue;
        }
        let slope = Slope {
            dx: point.x - current_point.x,
            dy: point.y - current_point.y,
        };
        let start = stroker.face(current_point, slope);
        if let Some(previous) = current {
            let clockwise = slope_compare(previous.device_vector, start.device_vector);
            if clockwise != 0 {
                stroker.outer_join(&previous, &start, clockwise < 0);
                stroker.inner_join(&previous, &start, clockwise < 0);
            }
        } else {
            if first.is_none() {
                first = Some(start);
            }
            stroker.cw.push(start.cw);
            stroker.ccw.push(start.ccw);
        }
        let end = Face {
            point,
            ccw: Point {
                x: start.ccw.x + slope.dx,
                y: start.ccw.y + slope.dy,
            },
            cw: Point {
                x: start.cw.x + slope.dx,
                y: start.cw.y + slope.dy,
            },
            ..start
        };
        stroker.cw.push(end.cw);
        stroker.ccw.push(end.ccw);
        current = Some(end);
        current_point = point;
    }
    let mut polygon = Polygon {
        limits,
        edges: Vec::new(),
    };
    let mut ccw = std::mem::take(&mut stroker.ccw);
    if let Some(face) = current {
        stroker.add_cap(&face, &mut ccw);
    }
    polygon.add_contour(&ccw, -1);
    if let Some(face) = first {
        // The leading cap faces backwards: everything reversed.
        let reversed = Face {
            user_vector: (-face.user_vector.0, -face.user_vector.1),
            device_vector: Slope {
                dx: -face.device_vector.dx,
                dy: -face.device_vector.dy,
            },
            cw: face.ccw,
            ccw: face.cw,
            ..face
        };
        let mut leading = vec![face.cw];
        stroker.add_cap(&reversed, &mut leading);
        polygon.add_contour(&leading, -1);
    }
    polygon.add_contour(&stroker.cw, 1);
    polygon.edges
}
