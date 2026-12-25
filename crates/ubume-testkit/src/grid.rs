//! Cell grids: what a terminal shows after reading a stream, one cell at a time, for
//! comparing two implementations whose escape sequences differ but whose screens must not.

use std::num::NonZeroU16;

/// A cell's foreground or background color as the terminal resolved it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CellColor {
    Default,
    /// A palette entry; the eight basic colors and their bright forms are entries 0 to 15.
    Indexed(u8),
    Rgb(u8, u8, u8),
}

impl From<vt100::Color> for CellColor {
    fn from(color: vt100::Color) -> CellColor {
        match color {
            vt100::Color::Default => CellColor::Default,
            vt100::Color::Idx(index) => CellColor::Indexed(index),
            vt100::Color::Rgb(red, green, blue) => CellColor::Rgb(red, green, blue),
        }
    }
}

/// One screen cell. Strikethrough is not here: the emulator does not track it, so assert it
/// on the byte stream where it matters.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Cell {
    /// The character and any combining marks; a space for a cell nothing was written to, and
    /// empty for the second half of a wide character.
    pub text: String,
    pub fg: CellColor,
    pub bg: CellColor,
    pub bold: bool,
    pub dim: bool,
    pub italic: bool,
    pub underline: bool,
    pub inverse: bool,
}

impl Cell {
    fn from_emulator(cell: &vt100::Cell) -> Cell {
        let text = if cell.has_contents() {
            cell.contents().to_string()
        } else if cell.is_wide_continuation() {
            String::new()
        } else {
            " ".to_string()
        };
        Cell {
            text,
            fg: cell.fgcolor().into(),
            bg: cell.bgcolor().into(),
            bold: cell.bold(),
            dim: cell.dim(),
            italic: cell.italic(),
            underline: cell.underline(),
            inverse: cell.inverse(),
        }
    }

    /// Whether the cell looks like an untouched one. Foreground attributes of a blank cell
    /// are invisible, so only the background, underline and inversion count.
    fn is_blank(&self) -> bool {
        self.text == " " && self.bg == CellColor::Default && !self.underline && !self.inverse
    }

    /// Whether two cells look the same on screen.
    pub fn looks_like(&self, other: &Cell) -> bool {
        self == other || (self.is_blank() && other.is_blank())
    }
}

/// The visible cells of a screen, row by row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Grid {
    pub columns: u16,
    pub rows: Vec<Vec<Cell>>,
}

impl Grid {
    /// The grid of an emulator's visible screen.
    pub fn from_screen(screen: &vt100::Screen) -> Grid {
        let (rows, columns) = screen.size();
        let cells = (0..rows.get())
            .map(|row| {
                (0..columns.get())
                    .map(|column| {
                        screen
                            .cell(row, column)
                            .map(Cell::from_emulator)
                            .expect("a cell inside the screen")
                    })
                    .collect()
            })
            .collect();
        Grid {
            columns: columns.get(),
            rows: cells,
        }
    }

    /// The grid a terminal of this size shows after reading `text` from the top-left corner.
    /// A bare line feed starts a new line at column zero, as in a rendered frame.
    pub fn from_ansi(text: &str, columns: u16, rows: u16) -> Grid {
        let size = |value: u16| NonZeroU16::new(value.max(1)).expect("a positive size");
        let mut parser = vt100::Parser::new(size(rows), size(columns), 0);
        let mut previous = 0u8;
        let mut bytes = Vec::with_capacity(text.len() + 16);
        for &byte in text.as_bytes() {
            if byte == b'\n' && previous != b'\r' {
                bytes.push(b'\r');
            }
            bytes.push(byte);
            previous = byte;
        }
        parser.process(&bytes);
        Grid::from_screen(parser.screen())
    }

    /// Each row's text with trailing spaces removed.
    pub fn text(&self) -> Vec<String> {
        self.rows
            .iter()
            .map(|row| {
                row.iter()
                    .map(|cell| cell.text.as_str())
                    .collect::<String>()
                    .trim_end()
                    .to_string()
            })
            .collect()
    }

    /// The cells that look different in `want`, as `row, column: got … want …` lines, at most
    /// `limit` of them. Empty when the two screens look the same.
    pub fn differences(&self, want: &Grid, limit: usize) -> Vec<String> {
        let mut found = Vec::new();
        if self.columns != want.columns || self.rows.len() != want.rows.len() {
            found.push(format!(
                "size: got {}x{}, want {}x{}",
                self.columns,
                self.rows.len(),
                want.columns,
                want.rows.len()
            ));
            return found;
        }
        for (row, (got_row, want_row)) in self.rows.iter().zip(&want.rows).enumerate() {
            for (column, (got, expected)) in got_row.iter().zip(want_row).enumerate() {
                if !got.looks_like(expected) {
                    if found.len() == limit {
                        found.push("…".to_string());
                        return found;
                    }
                    found.push(format!(
                        "row {row}, column {column}: got {got:?} want {expected:?}"
                    ));
                }
            }
        }
        found
    }

    /// Panics with the differing cells and both screens' text when the grids look different.
    #[track_caller]
    pub fn assert_looks_like(&self, want: &Grid, what: &str) {
        let differences = self.differences(want, 12);
        assert!(
            differences.is_empty(),
            "{what}: the screens differ\n{}\n--- got\n{}\n--- want\n{}",
            differences.join("\n"),
            self.text().join("\n"),
            want.text().join("\n")
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn different_escape_sequences_with_the_same_cells_compare_equal() {
        let one = Grid::from_ansi(
            "\x1b[1;31mred\x1b[0m plain\n\x1b[38;2;1;2;3mrgb\x1b[39m",
            12,
            3,
        );
        let other = Grid::from_ansi(
            "\x1b[31m\x1b[1mred\x1b[22m\x1b[39m plain\x1b[K\r\n\x1b[38;2;1;2;3mrgb\x1b[m   ",
            12,
            3,
        );
        one.assert_looks_like(&other, "styles");
        assert_eq!(one.text(), ["red plain", "rgb", ""]);
        assert_eq!(one.rows[0][0].fg, CellColor::Indexed(1));
        assert!(one.rows[0][0].bold);
        assert_eq!(one.rows[1][0].fg, CellColor::Rgb(1, 2, 3));
    }

    #[test]
    fn a_changed_color_or_character_is_reported_by_position() {
        let one = Grid::from_ansi("ab\x1b[44m \x1b[0m", 4, 1);
        let other = Grid::from_ansi("ax ", 4, 1);
        let differences = one.differences(&other, 10);
        assert_eq!(differences.len(), 2, "{differences:?}");
        assert!(differences[0].starts_with("row 0, column 1"));
        assert!(differences[1].starts_with("row 0, column 2"));
    }

    #[test]
    fn wide_characters_take_two_cells() {
        let grid = Grid::from_ansi("漢x", 4, 1);
        assert_eq!(grid.rows[0][0].text, "漢");
        assert_eq!(grid.rows[0][1].text, "");
        assert_eq!(grid.rows[0][2].text, "x");
    }
}
