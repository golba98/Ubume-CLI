//! A terminal emulator for asserting what bytes leave on screen and in scrollback.

use std::num::NonZeroU16;

fn size(value: u16) -> NonZeroU16 {
    NonZeroU16::new(value.max(1)).expect("clamped to at least one")
}

/// An in-memory terminal. Feed it the bytes a renderer wrote, then inspect the result.
pub struct Screen {
    parser: vt100::Parser,
}

impl Screen {
    pub fn new(columns: u16, rows: u16) -> Self {
        Self {
            parser: vt100::Parser::new(size(rows), size(columns), 100_000),
        }
    }

    pub fn feed(&mut self, bytes: &[u8]) {
        self.parser.process(bytes);
    }

    pub fn resize(&mut self, columns: u16, rows: u16) {
        self.parser.screen_mut().set_size(size(rows), size(columns));
    }

    pub fn inner(&self) -> &vt100::Screen {
        self.parser.screen()
    }

    fn visible_rows(&self) -> Vec<String> {
        let (_, columns) = self.parser.screen().size();
        self.parser
            .screen()
            .rows(0, columns.get())
            .map(|row| row.trim_end().to_string())
            .collect()
    }

    /// The visible rows, top to bottom, without trailing spaces.
    pub fn viewport(&self) -> Vec<String> {
        self.visible_rows()
    }

    /// Rows that have scrolled off the top.
    pub fn scrollback_len(&mut self) -> usize {
        // The emulator reports the scroll offset it clamped to, which is the total.
        self.parser.screen_mut().set_scrollback(usize::MAX);
        let length = self.parser.screen().scrollback();
        self.parser.screen_mut().set_scrollback(0);
        length
    }

    /// The rows that have scrolled off the top, oldest first.
    pub fn scrollback_rows(&mut self) -> Vec<String> {
        let scrollback = self.scrollback_len();
        let mut rows = Vec::new();
        for offset in (1..=scrollback).rev() {
            self.parser.screen_mut().set_scrollback(offset);
            rows.extend(self.visible_rows().into_iter().next());
        }
        self.parser.screen_mut().set_scrollback(0);
        rows
    }

    /// Everything a user could scroll through: scrollback then the viewport, without the
    /// blank rows below the last row that has content.
    pub fn transcript(&mut self) -> Vec<String> {
        let mut rows = self.scrollback_rows();
        rows.extend(self.visible_rows());
        while rows.last().is_some_and(String::is_empty) {
            rows.pop();
        }
        rows
    }

    /// Scrollback, viewport, cursor and modes as text, for failure messages and exploration.
    pub fn describe(&mut self) -> String {
        let mut text = String::new();
        for row in self.scrollback_rows() {
            text.push_str(&format!("  ^|{row}\n"));
        }
        for (index, row) in self.visible_rows().iter().enumerate() {
            text.push_str(&format!("{index:>3}|{row}\n"));
        }
        let (row, column) = self.cursor();
        text.push_str(&format!(
            "cursor row {row} column {column}; alternate screen {}; cursor hidden {}; bracketed paste {}\n",
            self.alternate_screen(),
            self.cursor_hidden(),
            self.bracketed_paste()
        ));
        text
    }

    /// The cursor as `(row, column)`, zero-based.
    /// The visible cells with their colors and attributes.
    pub fn grid(&self) -> crate::Grid {
        crate::Grid::from_screen(self.inner())
    }

    pub fn cursor(&self) -> (u16, u16) {
        self.parser.screen().cursor_position()
    }

    pub fn alternate_screen(&self) -> bool {
        self.parser.screen().alternate_screen()
    }

    pub fn cursor_hidden(&self) -> bool {
        self.parser.screen().hide_cursor()
    }

    pub fn bracketed_paste(&self) -> bool {
        self.parser.screen().bracketed_paste()
    }
}
