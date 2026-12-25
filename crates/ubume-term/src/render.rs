//! The renderer: sole owner of what is on the terminal.
//!
//! The main screen lives in the normal buffer. Finished rows ("history") are written once and
//! scroll into the terminal's own scrollback; a variable-height live region is rewritten below
//! them. Overlays take over the alternate screen. After every frame the cursor rests at
//! column 0 of the line below the last row written, so the live region plus one line must fit
//! in the viewport.
//!
//! Each operation is a single write inside a synchronized update:
//!
//! | Operation | Written |
//! |---|---|
//! | First frame | history and live rows from the cursor down; nothing above is touched |
//! | Live redraw (throttled) | cursor up, live rows, erase-below when shorter |
//! | Append history (immediate) | cursor up, new history rows, live rows, erase-below |
//! | Full repaint | clear, all history, live rows |
//! | Overlay enter / redraw | enter alternate screen and clear / home, overlay rows |
//! | Overlay exit | leave alternate screen, then an append or full repaint |

use std::io::{self, Write};
use std::time::{Duration, Instant};

use ubume_text::{units, width};

use crate::chunk::chunks;
use crate::color::{ColorDepth, encode_line};
use crate::seq;
use crate::style::{Line, Run};

/// How long redraws of small parts are held back after one that was written: Ink's default of 30
/// frames a second. Redraws within that time are written as one at its end, and the next one is
/// written directly again.
pub const LIVE_THROTTLE: Duration = Duration::from_millis(34);

/// How a full repaint clears the screen first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Clear {
    /// The visible screen only; scrollback is kept (Ctrl+L on a short transcript).
    Viewport,
    /// The screen and scrollback (`/clear`, a width change, a theme change).
    Transcript,
}

impl Clear {
    fn sequence(self) -> &'static str {
        match self {
            Clear::Viewport => seq::CLEAR_VIEWPORT,
            Clear::Transcript => seq::CLEAR_TRANSCRIPT,
        }
    }
}

/// What the screen should show.
#[derive(Debug, Clone, Copy)]
pub enum Frame<'a> {
    /// The chat screen. `history` is every finished row at the current width; rows already
    /// written are skipped. A new `generation` means history was rebuilt (cleared, or laid
    /// out again at another width) and forces a full repaint, as does `clear`.
    Main {
        generation: u64,
        history: &'a [Line],
        live: &'a [Line],
        clear: Option<Clear>,
        /// Write changed live rows without waiting. Ink does so for every change of the
        /// component that holds its `<Static>`, such as streamed text or a typed key, and holds
        /// back only what changes inside a smaller part, such as a spinner.
        at_once: bool,
    },
    /// A full-screen overlay on the alternate screen.
    Overlay { rows: &'a [Line] },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RenderOptions {
    /// For the live rows and overlays.
    pub depth: ColorDepth,
    /// For the rows of the history.
    pub history_depth: ColorDepth,
    /// Bracket frames in synchronized-update markers.
    pub synchronized: bool,
    /// Enable the kitty keyboard protocol while running.
    pub kitty_keyboard: bool,
    pub throttle: Duration,
}

impl Default for RenderOptions {
    fn default() -> Self {
        Self {
            depth: ColorDepth::TrueColor,
            history_depth: ColorDepth::TrueColor,
            synchronized: true,
            kitty_keyboard: false,
            throttle: LIVE_THROTTLE,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Target {
    Main,
    Overlay,
}

/// A live redraw held back by the throttle. Rows are already encoded.
struct Pending {
    target: Target,
    rows: Vec<String>,
}

pub struct Renderer<W: Write> {
    out: W,
    options: RenderOptions,
    columns: usize,
    rows: usize,
    active: bool,
    /// Generation of the history on the main screen, once anything was written.
    generation: Option<u64>,
    /// The main screen no longer matches what was written (the width changed, or something
    /// else drew on it), so the next main frame clears and writes everything again.
    stale: bool,
    /// The same for the alternate screen.
    overlay_stale: bool,
    /// History rows already written.
    written: usize,
    /// Live rows on the main screen, encoded.
    live: Vec<String>,
    alt: bool,
    /// Rows on the alternate screen, encoded.
    overlay: Vec<String>,
    /// When the redraw that holds back the ones after it was written.
    last_live_write: Option<Instant>,
    pending: Option<Pending>,
}

/// Cuts a line to at most `columns` columns. A row wider than the terminal would wrap and
/// break the renderer's row accounting.
fn clip(line: &Line, columns: usize) -> Line {
    let mut clipped = Line::new();
    let mut used = 0;
    for run in &line.runs {
        let run_width = width(&run.text);
        if used + run_width <= columns {
            clipped.runs.push(run.clone());
            used += run_width;
            continue;
        }
        let mut text = String::new();
        for unit in units(&run.text) {
            if used + unit.width > columns {
                break;
            }
            text.push_str(unit.text);
            used += unit.width;
        }
        if !text.is_empty() {
            clipped.runs.push(Run {
                text,
                style: run.style,
            });
        }
        break;
    }
    clipped
}

impl<W: Write> Renderer<W> {
    pub fn new(out: W, options: RenderOptions, columns: u16, rows: u16) -> Self {
        Self {
            out,
            options,
            columns: usize::from(columns.max(1)),
            rows: usize::from(rows.max(1)),
            active: false,
            generation: None,
            stale: false,
            overlay_stale: false,
            written: 0,
            live: Vec::new(),
            alt: false,
            overlay: Vec::new(),
            last_live_write: None,
            pending: None,
        }
    }

    pub fn options(&self) -> RenderOptions {
        self.options
    }

    /// History rows written so far in the current generation.
    pub fn written(&self) -> usize {
        self.written
    }

    pub fn in_overlay(&self) -> bool {
        self.alt
    }

    pub fn into_inner(self) -> W {
        self.out
    }

    pub fn writer(&mut self) -> &mut W {
        &mut self.out
    }

    /// Takes over the terminal: scrolling stays native (no mouse reporting), paste is
    /// bracketed, and the real cursor is hidden because the composer draws its own.
    pub fn start(&mut self) -> io::Result<()> {
        let mut out = String::new();
        out.push_str(seq::MOUSE_DISABLE);
        out.push_str(seq::BRACKETED_PASTE_ENABLE);
        if self.options.kitty_keyboard {
            out.push_str(seq::KITTY_KEYBOARD_PUSH);
        }
        out.push_str(seq::CURSOR_HIDE);
        self.active = true;
        self.write(&out)
    }

    /// Writes bytes that are not part of a frame (a title, an image payload).
    pub fn write_raw(&mut self, bytes: &str) -> io::Result<()> {
        self.write(bytes)
    }

    /// Records the terminal's size. Terminals re-wrap what is on screen when the width
    /// changes, so after one the next main frame is a full repaint: present history laid out
    /// for the new width.
    pub fn resize(&mut self, columns: u16, rows: u16) {
        let (columns, rows) = (usize::from(columns.max(1)), usize::from(rows.max(1)));
        if columns != self.columns {
            self.stale = self.generation.is_some();
        }
        if (columns, rows) != (self.columns, self.rows) {
            self.overlay_stale = self.alt;
        }
        self.columns = columns;
        self.rows = rows;
    }

    fn encode(&self, line: &Line) -> String {
        self.encode_at(line, self.options.depth)
    }

    fn encode_at(&self, line: &Line, depth: ColorDepth) -> String {
        let mut out = String::new();
        let line_width = line.width();
        if line_width > self.columns {
            encode_line(&clip(line, self.columns), depth, &mut out);
            return out;
        }
        encode_line(line, depth, &mut out);
        // A full-width row leaves the cursor pending a wrap, where erase-line would eat the
        // last cell; there is nothing right of it to erase anyway.
        if line_width < self.columns {
            out.push_str(seq::ERASE_LINE_END);
        }
        out
    }

    fn write(&mut self, bytes: &str) -> io::Result<()> {
        for piece in chunks(bytes.as_bytes()) {
            self.out.write_all(piece)?;
        }
        self.out.flush()
    }

    fn begin(&self) -> String {
        if self.options.synchronized {
            seq::SYNC_BEGIN.to_string()
        } else {
            String::new()
        }
    }

    fn end(&mut self, mut out: String) -> io::Result<()> {
        if self.options.synchronized {
            out.push_str(seq::SYNC_END);
        }
        self.write(&out)
    }

    /// Appends rows from the cursor down, each ending the line it is on.
    fn push_rows<'r>(out: &mut String, rows: impl IntoIterator<Item = &'r String>) {
        for row in rows {
            out.push_str(row);
            out.push_str("\r\n");
        }
    }

    /// The cursor movement back to the first live row. The live region never exceeds the
    /// viewport, but the viewport may have shrunk since it was drawn.
    fn to_live_start(&self) -> String {
        format!(
            "{}\r",
            seq::cursor_up(self.live.len().min(self.rows.saturating_sub(1)))
        )
    }

    /// Whether a throttled redraw may be written at `now`.
    fn throttle_open(&self, now: Instant) -> bool {
        self.last_live_write
            .is_none_or(|last| now.saturating_duration_since(last) >= self.options.throttle)
    }

    /// When a held-back redraw is due.
    pub fn next_deadline(&self) -> Option<Instant> {
        self.pending.as_ref()?;
        Some(
            self.last_live_write
                .map_or_else(Instant::now, |last| last + self.options.throttle),
        )
    }

    /// Writes the held-back redraw if it is due.
    pub fn on_deadline(&mut self, now: Instant) -> io::Result<()> {
        if self.pending.is_some() && self.throttle_open(now) {
            self.flush_pending()?;
        }
        Ok(())
    }

    fn flush_pending(&mut self) -> io::Result<()> {
        let Some(pending) = self.pending.take() else {
            return Ok(());
        };
        // As in Ink, a held-back redraw ends the wait and does not start another one.
        self.last_live_write = None;
        match pending.target {
            Target::Main if !self.alt => self.redraw_live(pending.rows),
            Target::Overlay if self.alt => self.redraw_overlay(pending.rows),
            // The screen changed mode after this frame was held back; it is stale.
            _ => Ok(()),
        }
    }

    fn redraw_live(&mut self, rows: Vec<String>) -> io::Result<()> {
        let mut out = self.begin();
        out.push_str(&self.to_live_start());
        Self::push_rows(&mut out, &rows);
        if rows.len() < self.live.len() {
            out.push_str(seq::ERASE_BELOW);
        }
        self.live = rows;
        self.end(out)
    }

    fn overlay_body(&self, rows: &[String]) -> String {
        // Absolute positioning, and no newline after the last row: an overlay as tall as the
        // screen must not scroll it.
        let mut out = String::from(seq::CURSOR_HOME);
        out.push_str(&rows.join("\r\n"));
        if rows.len() < self.overlay.len() {
            // Step below the last row first so erase-below cannot touch it.
            if !rows.is_empty() {
                out.push_str("\r\n");
            }
            out.push_str(seq::ERASE_BELOW);
        }
        out
    }

    fn redraw_overlay(&mut self, rows: Vec<String>) -> io::Result<()> {
        let mut out = self.begin();
        out.push_str(&self.overlay_body(&rows));
        self.overlay = rows;
        self.end(out)
    }

    /// Shows a frame. Anything that adds history, clears, or switches screens is written at
    /// once, as are live rows that ask for it. Any other change of the live rows is throttled,
    /// and an unchanged frame writes nothing.
    pub fn present(&mut self, frame: Frame<'_>, now: Instant) -> io::Result<()> {
        match frame {
            Frame::Main {
                generation,
                history,
                live,
                clear,
                at_once,
            } => self.present_main(generation, history, live, clear, at_once, now),
            Frame::Overlay { rows } => self.present_overlay(rows, now),
        }
    }

    fn present_main(
        &mut self,
        generation: u64,
        history: &[Line],
        live: &[Line],
        clear: Option<Clear>,
        at_once: bool,
        now: Instant,
    ) -> io::Result<()> {
        // The very first frame is drawn from wherever the cursor is, like any program's
        // output: the shell history above it is the user's and stays.
        let first = self.generation.is_none() && !self.stale;
        let rebuilt = !first
            && (self.stale || self.generation != Some(generation) || history.len() < self.written);
        let clear = if rebuilt {
            Some(clear.unwrap_or(Clear::Transcript))
        } else {
            clear
        };
        let new_history = if clear.is_some() {
            history
        } else {
            &history[self.written..]
        };
        let live_rows: Vec<String> = live.iter().map(|line| self.encode(line)).collect();

        if clear.is_none() && new_history.is_empty() && !self.alt {
            if live_rows == self.live {
                self.pending = None;
                return Ok(());
            }
            self.generation = Some(generation);
            if at_once {
                // Past the throttle, which neither delays it nor counts it.
                self.pending = None;
                return self.redraw_live(live_rows);
            }
            if self.throttle_open(now) {
                self.pending = None;
                self.last_live_write = Some(now);
                return self.redraw_live(live_rows);
            }
            self.pending = Some(Pending {
                target: Target::Main,
                rows: live_rows,
            });
            return Ok(());
        }

        self.pending = None;
        let mut out = self.begin();
        if self.alt {
            out.push_str(seq::ALT_SCREEN_LEAVE);
            self.alt = false;
            self.overlay.clear();
            self.overlay_stale = false;
        }
        let previous = match clear {
            Some(clear) => {
                out.push_str(clear.sequence());
                0
            }
            None => {
                out.push_str(&self.to_live_start());
                self.live.len()
            }
        };
        let history_rows: Vec<String> = new_history
            .iter()
            .map(|line| self.encode_at(line, self.options.history_depth))
            .collect();
        Self::push_rows(&mut out, &history_rows);
        Self::push_rows(&mut out, &live_rows);
        if history_rows.len() + live_rows.len() < previous {
            out.push_str(seq::ERASE_BELOW);
        }
        self.generation = Some(generation);
        self.stale = false;
        self.written = history.len();
        self.live = live_rows;
        self.end(out)
    }

    fn present_overlay(&mut self, rows: &[Line], now: Instant) -> io::Result<()> {
        let visible = &rows[..rows.len().min(self.rows)];
        let encoded: Vec<String> = visible.iter().map(|line| self.encode(line)).collect();

        if self.alt && self.overlay_stale {
            // The terminal re-wrapped the alternate screen; start it over.
            self.pending = None;
            self.overlay_stale = false;
            self.overlay.clear();
            let mut out = self.begin();
            out.push_str("\u{1B}[2J");
            out.push_str(&self.overlay_body(&encoded));
            self.overlay = encoded;
            self.last_live_write = Some(now);
            return self.end(out);
        }
        if self.alt {
            if encoded == self.overlay {
                self.pending = None;
                return Ok(());
            }
            if self.throttle_open(now) {
                self.pending = None;
                self.last_live_write = Some(now);
                return self.redraw_overlay(encoded);
            }
            self.pending = Some(Pending {
                target: Target::Overlay,
                rows: encoded,
            });
            return Ok(());
        }

        self.pending = None;
        let mut out = self.begin();
        out.push_str(seq::ALT_SCREEN_ENTER);
        out.push_str("\u{1B}[2J");
        self.alt = true;
        self.overlay.clear();
        out.push_str(&self.overlay_body(&encoded));
        self.overlay = encoded;
        self.end(out)
    }

    /// Hands the terminal to something else (an external editor, a child process): modes are
    /// restored and the alternate screen is left. [`Renderer::resume`] takes it back.
    pub fn suspend(&mut self) -> io::Result<()> {
        if !self.active {
            return Ok(());
        }
        self.pending = None;
        let mut out = String::new();
        if self.alt {
            out.push_str(seq::ALT_SCREEN_LEAVE);
            self.alt = false;
            self.overlay.clear();
        }
        if self.options.kitty_keyboard {
            out.push_str(seq::KITTY_KEYBOARD_POP);
        }
        out.push_str(seq::CURSOR_SHOW);
        out.push_str(seq::MOUSE_DISABLE);
        out.push_str(seq::BRACKETED_PASTE_DISABLE);
        self.active = false;
        self.write(&out)
    }

    /// Takes the terminal back after [`Renderer::suspend`]. Whatever ran in between may have
    /// drawn anywhere, so the next main frame is a full repaint.
    pub fn resume(&mut self) -> io::Result<()> {
        self.stale = true;
        self.written = 0;
        self.live.clear();
        self.start()
    }

    /// Leaves the terminal as the shell expects it. The last frame stays on screen with the
    /// cursor on the line below it.
    pub fn shutdown(&mut self) -> io::Result<()> {
        self.flush_pending()?;
        self.suspend()
    }
}
