//! Ink's `Output`: a grid of styled cells that text is written into, with clipping, turned
//! into one escape string per row at the end.

use std::collections::BTreeMap;

use ubume_text::ansi;
use ubume_text::string_width;

use crate::styled::{StyledChar, styled_chars, styled_chars_to_string};
use crate::text_style::TextStyle;

/// A clipping rectangle; an axis without bounds is not clipped.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Clip {
    pub(crate) x1: Option<f64>,
    pub(crate) x2: Option<f64>,
    pub(crate) y1: Option<f64>,
    pub(crate) y2: Option<f64>,
}

enum Operation {
    Write {
        x: f64,
        y: f64,
        text: String,
        transform: Option<TextStyle>,
    },
    Clip(Clip),
    Unclip,
}

/// A position in a JavaScript array: only whole, non-negative numbers address elements;
/// anything else names a property that never shows in the output.
fn array_index(value: f64) -> Option<usize> {
    (value >= 0.0 && value.fract() == 0.0 && value < 4_294_967_295.0).then_some(value as usize)
}

/// The operations written so far and the size of the grid they are drawn on.
pub(crate) struct Output {
    width: f64,
    height: f64,
    operations: Vec<Operation>,
}

fn space() -> StyledChar {
    StyledChar {
        value: " ".to_string(),
        styles: Vec::new(),
    }
}

/// A row of cells by column. Ink's rows are JavaScript arrays that writes past the end make
/// sparse; the holes are dropped when the row is printed, so a map in column order keeps
/// the same cells without filling the holes.
type Row = BTreeMap<usize, StyledChar>;

impl Output {
    pub(crate) fn new(width: f64, height: f64) -> Output {
        Output {
            width,
            height,
            operations: Vec::new(),
        }
    }

    /// Queues text at a position. Empty text is ignored.
    pub(crate) fn write(&mut self, x: f64, y: f64, text: String, transform: Option<TextStyle>) {
        if text.is_empty() {
            return;
        }
        self.operations.push(Operation::Write {
            x,
            y,
            text,
            transform,
        });
    }

    pub(crate) fn clip(&mut self, clip: Clip) {
        self.operations.push(Operation::Clip(clip));
    }

    pub(crate) fn unclip(&mut self) {
        self.operations.push(Operation::Unclip);
    }

    /// Draws every operation and returns the rows joined with line feeds, each row's
    /// trailing unstyled whitespace removed, as Ink's `Output.get()` does.
    pub(crate) fn get(&self) -> String {
        let mut rows: Vec<Row> = Vec::new();
        let mut y = 0.0;
        while y < self.height {
            let mut row = Row::new();
            let mut x = 0.0;
            while x < self.width {
                row.insert(row.len(), space());
                x += 1.0;
            }
            rows.push(row);
            y += 1.0;
        }

        let mut clips: Vec<Clip> = Vec::new();
        for operation in &self.operations {
            match operation {
                Operation::Clip(clip) => clips.push(*clip),
                Operation::Unclip => {
                    clips.pop();
                }
                Operation::Write {
                    x,
                    y,
                    text,
                    transform,
                } => {
                    let (mut x, mut y) = (*x, *y);
                    let mut lines: Vec<String> = text.split('\n').map(str::to_string).collect();
                    if let Some(clip) = clips.last() {
                        let horizontal = clip.x1.zip(clip.x2);
                        let vertical = clip.y1.zip(clip.y2);
                        if let Some((x1, x2)) = horizontal {
                            let width = ansi::widest_line(text) as f64;
                            if x + width < x1 || x > x2 {
                                continue;
                            }
                        }
                        if let Some((y1, y2)) = vertical {
                            let height = lines.len() as f64;
                            if y + height < y1 || y > y2 {
                                continue;
                            }
                        }
                        if let Some((x1, x2)) = horizontal {
                            lines = lines
                                .iter()
                                .map(|line| {
                                    let from = if x < x1 { x1 - x } else { 0.0 };
                                    let width = string_width(line) as f64;
                                    let to = if x + width > x2 { x2 - x } else { width };
                                    slice_columns(line, from, to)
                                })
                                .collect();
                            if x < x1 {
                                x = x1;
                            }
                        }
                        if let Some((y1, y2)) = vertical {
                            let from = if y < y1 { y1 - y } else { 0.0 };
                            let height = lines.len() as f64;
                            let to = if y + height > y2 { y2 - y } else { height };
                            lines = js_slice(&lines, from, to);
                            if y < y1 {
                                y = y1;
                            }
                        }
                    }

                    let mut offset_y = 0.0;
                    for line in &lines {
                        let Some(row_index) = array_index(y + offset_y) else {
                            continue;
                        };
                        let Some(current) = rows.get_mut(row_index) else {
                            continue;
                        };
                        let line = match transform {
                            Some(style) => style.apply(line),
                            None => line.clone(),
                        };
                        let characters = styled_chars(&line);
                        if characters.is_empty() {
                            offset_y += 1.0;
                            continue;
                        }
                        write_characters(current, x, characters);
                        offset_y += 1.0;
                    }
                }
            }
        }

        rows.iter()
            .map(|row| {
                let cells: Vec<&StyledChar> = row.values().collect();
                ubume_text::js::trim_end(&styled_chars_to_string(&cells)).to_string()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// `array.slice(from, to)` with JavaScript's number handling.
fn js_slice<T: Clone>(items: &[T], from: f64, to: f64) -> Vec<T> {
    let length = items.len() as f64;
    let clamp = |value: f64| -> usize {
        let value = if value.is_nan() { 0.0 } else { value.trunc() };
        let value = if value < 0.0 {
            (length + value).max(0.0)
        } else {
            value.min(length)
        };
        value as usize
    };
    let (start, end) = (clamp(from), clamp(to));
    if start >= end {
        return Vec::new();
    }
    items[start..end].to_vec()
}

/// `sliceAnsi(line, from, to)` for the whole-number columns clipping produces.
fn slice_columns(line: &str, from: f64, to: f64) -> String {
    let from = if from.is_finite() && from > 0.0 {
        from.ceil() as usize
    } else {
        0
    };
    let to = if to.is_finite() && to > 0.0 {
        to.ceil() as usize
    } else {
        0
    };
    ansi::slice(line, from, Some(to))
}

/// Writes styled characters into a row from column `x`, as `Output.get` does: wide
/// characters take their width in cells, the cells they cover become empty placeholders,
/// and a wide character cut by the write is blanked.
fn write_characters(row: &mut Row, x: f64, characters: Vec<StyledChar>) {
    let mut offset_x = x;
    if let Some(index) = array_index(offset_x)
        && index > 0
        && row.get(&index).is_some_and(|cell| cell.value.is_empty())
        && row
            .get(&(index - 1))
            .is_some_and(|cell| string_width(&cell.value) > 1)
    {
        row.insert(index - 1, space());
    }
    for character in characters {
        let width = string_width(&character.value).max(1);
        let styles = character.styles.clone();
        if let Some(index) = array_index(offset_x) {
            row.insert(index, character);
        }
        for extra in 1..width {
            if let Some(index) = array_index(offset_x + extra as f64) {
                row.insert(
                    index,
                    StyledChar {
                        value: String::new(),
                        styles: styles.clone(),
                    },
                );
            }
        }
        offset_x += width as f64;
    }
    if let Some(index) = array_index(offset_x)
        && row.get(&index).is_some_and(|cell| cell.value.is_empty())
    {
        row.insert(index, space());
    }
}
