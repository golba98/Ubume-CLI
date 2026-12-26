//! The terminal as the application holds it: what is drawn, what is typed, and the moments
//! when another program has it.

use std::io::{self, Write};
use std::sync::Arc;
use std::time::Instant;

use ubume_term::sys::{self, InputReader, RawMode, Size, Stdout};
use ubume_term::{Frame, RenderOptions, Renderer};

use super::input::{Delivery, InputPump};
use super::screen::{GraphicsOutput, ResizeFlow, SharedGraphics, shut_down};

/// The token of the logo's image probe; the application's own probes use other ones.
const GRAPHICS_PROBE: u64 = 0;

/// The parts of the terminal that are not a stream of bytes.
pub trait Device {
    /// The size in character cells, when the terminal reports a usable one.
    fn size(&self) -> Option<Size>;

    /// Takes the keyboard: keys arrive unprocessed, one by one.
    fn take_keyboard(&mut self) -> io::Result<()>;

    /// Gives the keyboard back; once this returns, another program gets every key.
    fn release_keyboard(&mut self);
}

/// The process's own terminal.
#[derive(Default)]
pub struct ProcessTerminal {
    raw: Option<RawMode>,
    /// The thread reading the keyboard.
    reader: Option<Arc<InputReader>>,
}

impl ProcessTerminal {
    /// The terminal whose keyboard `reader` reads.
    pub fn reading(reader: Arc<InputReader>) -> ProcessTerminal {
        ProcessTerminal {
            raw: None,
            reader: Some(reader),
        }
    }
}

impl Device for ProcessTerminal {
    fn size(&self) -> Option<Size> {
        sys::terminal_size()
    }

    fn take_keyboard(&mut self) -> io::Result<()> {
        self.raw = Some(RawMode::enable()?);
        if let Some(reader) = &self.reader {
            reader.resume();
        }
        Ok(())
    }

    fn release_keyboard(&mut self) {
        if let Some(reader) = &self.reader {
            reader.pause();
        }
        self.raw = None;
    }
}

/// The terminal.
pub struct Terminal {
    device: Box<dyn Device>,
    renderer: Renderer<GraphicsOutput<Box<dyn Write>>>,
    pump: InputPump,
    /// What follows a resize.
    pub resizes: ResizeFlow,
    graphics: Option<SharedGraphics>,
    /// Another program has the terminal.
    suspended: bool,
}

impl Terminal {
    /// The process's terminal, drawn to standard output.
    pub fn process(
        device: ProcessTerminal,
        options: RenderOptions,
        graphics: Option<SharedGraphics>,
    ) -> Terminal {
        Terminal::new(Box::new(device), Box::new(Stdout), options, graphics)
    }

    /// A terminal drawn to `out`.
    pub fn new(
        device: Box<dyn Device>,
        out: Box<dyn Write>,
        options: RenderOptions,
        graphics: Option<SharedGraphics>,
    ) -> Terminal {
        let size = device.size().unwrap_or(Size {
            columns: 80,
            rows: 24,
        });
        let out = GraphicsOutput::new(out, graphics.clone());
        Terminal {
            device,
            renderer: Renderer::new(out, options, size.columns, size.rows),
            pump: InputPump::new(Instant::now()),
            resizes: ResizeFlow::default(),
            graphics,
            suspended: false,
        }
    }

    /// The logo's image channel, where the terminal can be asked about images.
    pub fn graphics(&self) -> Option<&SharedGraphics> {
        self.graphics.as_ref()
    }

    /// The terminal's size right now.
    pub fn size(&self) -> Option<Size> {
        self.device.size()
    }

    /// The renderer, for taking over a new size.
    pub fn renderer(&mut self) -> &mut Renderer<impl Write + use<>> {
        &mut self.renderer
    }

    /// Takes the terminal: raw input, the modes the interface needs, no cursor. Returns input
    /// that was waiting.
    pub fn start(&mut self, now: Instant) -> io::Result<Vec<Delivery>> {
        self.device.take_keyboard()?;
        self.renderer.start()?;
        self.read_keys(now)
    }

    fn read_keys(&mut self, now: Instant) -> io::Result<Vec<Delivery>> {
        let resumed = self.pump.resume(now);
        if let Some(query) = resumed.write {
            self.renderer.write_raw(&query)?;
        }
        Ok(resumed.batch)
    }

    /// Hands the terminal to another program. Nothing is drawn until [`resume`](Self::resume).
    pub fn suspend(&mut self) -> io::Result<()> {
        if self.suspended {
            return Ok(());
        }
        self.suspended = true;
        self.pump.pause();
        self.device.release_keyboard();
        self.renderer.suspend()
    }

    /// Takes the terminal back; the next frame draws everything again.
    pub fn resume(&mut self, now: Instant) -> io::Result<Vec<Delivery>> {
        if !self.suspended {
            return Ok(Vec::new());
        }
        self.suspended = false;
        self.device.take_keyboard()?;
        self.renderer.resume()?;
        self.read_keys(now)
    }

    /// Whether another program has the terminal.
    pub fn is_suspended(&self) -> bool {
        self.suspended
    }

    /// Draws a frame, unless another program has the terminal.
    pub fn present(&mut self, frame: Frame<'_>, now: Instant) -> io::Result<()> {
        if self.suspended {
            return Ok(());
        }
        self.renderer.present(frame, now)
    }

    /// Writes something that is not part of a frame, such as a window title.
    pub fn write(&mut self, bytes: &str) -> io::Result<()> {
        if self.suspended || bytes.is_empty() {
            return Ok(());
        }
        self.renderer.write_raw(bytes)
    }

    /// Sends a probe; the reply arrives as [`Delivery::Reply`] with `token`.
    pub fn query(&mut self, data: &str, token: u64, now: Instant) -> io::Result<()> {
        match self.pump.query(data, token, now) {
            Some(query) => self.write(&query),
            None => Ok(()),
        }
    }

    /// Asks the terminal about its image support: once at first, and again (`refresh`) after
    /// a resize.
    pub fn probe_graphics(&mut self, refresh: bool, now: Instant) -> io::Result<()> {
        let probe = self
            .graphics
            .as_ref()
            .and_then(|graphics| graphics.borrow_mut().probe(refresh));
        match probe {
            Some(probe) => self.ask_graphics(&probe, now),
            None => Ok(()),
        }
    }

    /// Sends a question about the terminal's image support.
    pub fn ask_graphics(&mut self, question: &str, now: Instant) -> io::Result<()> {
        self.query(question, GRAPHICS_PROBE, now)
    }

    /// Places the logo's images again.
    pub fn refresh_placements(&mut self) -> io::Result<()> {
        let commands = self
            .graphics
            .as_ref()
            .map(|graphics| graphics.borrow().refresh_placements())
            .unwrap_or_default();
        self.write(&commands)
    }

    /// Splits one read into the batch the application handles. Replies about image support
    /// are taken out of it and recorded; the second value says whether there were any.
    pub fn feed(&mut self, bytes: &[u8], now: Instant) -> (Vec<Delivery>, bool) {
        let batch = self.pump.feed(bytes, now);
        self.keep_graphics_replies(batch)
    }

    /// The batch of the next input timer due at `now` (an Escape that was waiting for the
    /// rest of a sequence), as [`feed`](Self::feed) returns it.
    pub fn poll_input(&mut self, now: Instant) -> Option<(Vec<Delivery>, bool)> {
        let batch = self.pump.poll(now)?;
        Some(self.keep_graphics_replies(batch))
    }

    fn keep_graphics_replies(&self, mut batch: Vec<Delivery>) -> (Vec<Delivery>, bool) {
        let mut changed = false;
        batch.retain(|delivery| match (delivery, &self.graphics) {
            (Delivery::Reply { token, text }, Some(graphics)) if *token == GRAPHICS_PROBE => {
                changed |= graphics.borrow_mut().handle_reply(text);
                false
            }
            _ => true,
        });
        (batch, changed)
    }

    /// When the terminal next has something to do on its own.
    pub fn next_deadline(&self) -> Option<Instant> {
        [
            self.renderer.next_deadline(),
            self.pump.next_deadline(),
            self.resizes.next_deadline(),
        ]
        .into_iter()
        .flatten()
        .min()
    }

    /// Writes a redraw that was held back, if it is due.
    pub fn flush(&mut self, now: Instant) -> io::Result<()> {
        self.renderer.on_deadline(now)
    }

    /// Gives the terminal back for good.
    pub fn shut_down(&mut self) -> io::Result<()> {
        self.pump.dispose();
        if self.suspended {
            return Ok(());
        }
        let restored = shut_down(&mut self.renderer);
        self.device.release_keyboard();
        restored
    }
}
