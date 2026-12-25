//! A walking skeleton for the renderer and system layer: a tiny interactive program driven by
//! single keys, run by the pseudo-terminal tests. It is not part of the product.
//!
//! Keys: `a` finishes an item, `t` ticks the live counter, `+`/`-` grow and shrink the live
//! region, `o` toggles the overlay, `c` clears the transcript, `e` hands the terminal to a
//! program that reads a line, Ctrl+L repaints, `q` quits.

use std::io;
use std::process::ExitCode;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::Instant;

use ubume_term::sys::{self, RawMode, Signal, Size, Stdout, Stream};
use ubume_term::{Clear, Color, Frame, Line, RenderOptions, Renderer, ResizeCoalescer, Style, seq};
use ubume_text::wrap_plain;

enum Msg {
    Input(Vec<u8>),
    Signal(Signal),
}

struct App {
    size: Size,
    items: Vec<String>,
    /// The items wrapped for the current width.
    history: Vec<Line>,
    generation: u64,
    live_rows: usize,
    ticks: u64,
    repaints: u64,
    overlay: bool,
    /// A clear to apply to the next frame only.
    clear: Option<Clear>,
}

impl App {
    fn new(size: Size) -> Self {
        Self {
            size,
            items: Vec::new(),
            history: Vec::new(),
            generation: 1,
            live_rows: 1,
            ticks: 0,
            repaints: 0,
            overlay: false,
            clear: None,
        }
    }

    fn wrap(&self, item: &str) -> Vec<Line> {
        wrap_plain(item, usize::from(self.size.columns), None)
            .into_iter()
            .map(Line::plain)
            .collect()
    }

    /// Lays history out again, as after a width change or a clear.
    fn rebuild(&mut self) {
        self.history = self.items.iter().flat_map(|item| self.wrap(item)).collect();
        self.generation += 1;
    }

    fn set_size(&mut self, size: Size) {
        let width_changed = size.columns != self.size.columns;
        self.size = size;
        if width_changed {
            self.rebuild();
        }
    }

    /// Handles one key. Returns the exit code when the key ends the program.
    fn key(&mut self, byte: u8) -> Option<u8> {
        match byte {
            b'a' => {
                let item = format!("item {}: alpha beta gamma", self.items.len() + 1);
                self.history.extend(self.wrap(&item));
                self.items.push(item);
            }
            b't' => self.ticks += 1,
            b'+' => self.live_rows += 1,
            b'-' => self.live_rows = self.live_rows.saturating_sub(1).max(1),
            b'o' => self.overlay = !self.overlay,
            b'c' => {
                self.items.clear();
                self.rebuild();
            }
            // Ctrl+L: a short transcript is repainted in place and scrollback is left alone;
            // above eight entries (the app counts its header as one) scrollback is reset
            // too, since the rewritten history would otherwise be in it twice.
            0x0C => {
                self.repaints += 1;
                self.clear = Some(if self.items.len() + 1 > 8 {
                    Clear::Transcript
                } else {
                    Clear::Viewport
                });
            }
            b'q' => return Some(0),
            0x03 => return Some(130),
            _ => {}
        }
        None
    }

    fn present(&mut self, renderer: &mut Renderer<Stdout>, now: Instant) -> io::Result<()> {
        let Size { columns, rows } = self.size;
        if self.overlay {
            let mut title = Line::new();
            title.push(
                "overlay",
                Style {
                    bold: true,
                    ..Style::fg(Color::hex("#7dcfff").expect("a literal color"))
                },
            );
            title.push(&format!(" {columns}x{rows}"), Style::PLAIN);
            let rows = [title, Line::plain("press o to close")];
            return renderer.present(Frame::Overlay { rows: &rows }, now);
        }
        // Like the app this stands in for, the live region fills what is left of the screen
        // below history, so its last rows sit at the bottom; one row stays free for the cursor.
        let mut content = vec![Line::plain(format!(
            "live t{} r{} {columns}x{rows}",
            self.ticks, self.repaints
        ))];
        content.extend((2..=self.live_rows).map(|row| Line::plain(format!("live row {row}"))));
        let available = usize::from(rows).saturating_sub(1).max(1);
        content.truncate(available);
        let filler = available
            .saturating_sub(self.history.len())
            .saturating_sub(content.len());
        let mut live = vec![Line::new(); filler];
        live.append(&mut content);
        let frame = Frame::Main {
            generation: self.generation,
            history: &self.history,
            live: &live,
            clear: self.clear.take(),
            at_once: false,
        };
        renderer.present(frame, now)
    }
}

/// Stands in for an editor: a child process that reads the terminal itself.
fn read_a_line_elsewhere() -> io::Result<String> {
    let output = std::process::Command::new("/bin/sh")
        .args(["-c", "echo program ready >&2; read line; echo \"$line\""])
        .stdin(std::process::Stdio::inherit())
        .stderr(std::process::Stdio::inherit())
        .output()?;
    Ok(String::from_utf8_lossy(&output.stdout).trim_end().into())
}

fn run() -> io::Result<u8> {
    if !sys::is_tty(Stream::Stdin) || !sys::is_tty(Stream::Stdout) {
        eprintln!("This UI requires an interactive terminal.");
        return Ok(1);
    }
    let size = sys::terminal_size().unwrap_or(Size {
        columns: 80,
        rows: 24,
    });
    let mut raw = Some(RawMode::enable()?);
    std::panic::set_hook(Box::new(|info| {
        sys::restore_terminal();
        eprint!("{}\r\n{info}\r\n", seq::EMERGENCY_RESTORE);
    }));

    let (sender, inbox) = mpsc::channel();
    let input = sender.clone();
    let reader = sys::read_input(move |bytes| input.send(Msg::Input(bytes.to_vec())).is_ok())?;
    sys::watch_signals(move |signal| {
        let _ = sender.send(Msg::Signal(signal));
    })?;

    let mut app = App::new(size);
    let mut renderer = Renderer::new(Stdout, RenderOptions::default(), size.columns, size.rows);
    let mut resizes = ResizeCoalescer::default();
    renderer.start()?;

    let code = loop {
        app.present(&mut renderer, Instant::now())?;
        let deadline = [renderer.next_deadline(), resizes.next_deadline()]
            .into_iter()
            .flatten()
            .min();
        let message = match deadline {
            Some(deadline) => {
                match inbox.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                    Ok(message) => Some(message),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => break 1,
                }
            }
            None => match inbox.recv() {
                Ok(message) => Some(message),
                Err(_) => break 1,
            },
        };
        let now = Instant::now();
        let mut apply_size = false;
        match message {
            None => {
                renderer.on_deadline(now)?;
                apply_size = resizes.on_deadline(now);
            }
            // End of input: the terminal went away.
            Some(Msg::Input(bytes)) if bytes.is_empty() => break 129,
            Some(Msg::Input(bytes)) if bytes == b"e" => {
                reader.pause();
                renderer.suspend()?;
                drop(raw.take());
                let line = read_a_line_elsewhere()?;
                raw = Some(RawMode::enable()?);
                reader.resume();
                renderer.resume()?;
                let item = format!("the program read {line}");
                app.history.extend(app.wrap(&item));
                app.items.push(item);
            }
            Some(Msg::Input(bytes)) => {
                if let Some(code) = bytes.iter().find_map(|byte| app.key(*byte)) {
                    // Show the state the last keys produced before leaving.
                    app.present(&mut renderer, now)?;
                    break code;
                }
            }
            Some(Msg::Signal(Signal::Resize)) => apply_size = resizes.request(now),
            Some(Msg::Signal(Signal::Interrupt)) => break 130,
            Some(Msg::Signal(Signal::Terminate)) => break 143,
            Some(Msg::Signal(Signal::Hangup)) => break 129,
            Some(Msg::Signal(Signal::Continue)) => {}
        }
        if apply_size && let Some(size) = sys::terminal_size() {
            renderer.resize(size.columns, size.rows);
            app.set_size(size);
        }
    };
    renderer.shutdown()?;
    Ok(code)
}

fn main() -> ExitCode {
    match run() {
        Ok(code) => ExitCode::from(code),
        Err(error) => {
            sys::restore_terminal();
            eprintln!("term-skeleton: {error}");
            ExitCode::from(1)
        }
    }
}
