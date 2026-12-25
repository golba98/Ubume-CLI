//! Between the renderer and the terminal: the images that travel with frames, what follows a
//! resize, and giving the terminal back.
//!
//! A port of the parts of the reference's `src/index.tsx` and `frameLock.ts` that remain once
//! the renderer owns the screen.

use std::cell::RefCell;
use std::io::{self, Write};
use std::rc::Rc;
use std::time::{Duration, Instant};

use ubume_core::terminal::startup_graphics::StartupGraphicsChannel;
use ubume_term::chunk::chunks;
use ubume_term::sys::{self, Size};
use ubume_term::{Renderer, ResizeCoalescer, seq};
use ubume_ui::layout::{TerminalViewport, advance_terminal_viewport};

use super::state::State;
use crate::interactive::{GRAPHICS_REPROBE_DELAY_MS, KITTY_PLACEMENT_REFRESH_DELAYS_MS};

/// The logo's image channel, shared by the application (which stages images and reads what the
/// terminal supports) and the output (which sends them with the frames that show them).
pub type SharedGraphics = Rc<RefCell<StartupGraphicsChannel>>;

/// The terminal as the renderer writes to it. Each flushed write is one frame: the images it
/// shows go out ahead of it, and inline image rows are put in their places.
pub struct GraphicsOutput<W: Write> {
    out: W,
    graphics: Option<SharedGraphics>,
    frame: Vec<u8>,
}

impl<W: Write> GraphicsOutput<W> {
    /// An output to `out`. Without `graphics` everything passes through unchanged.
    pub fn new(out: W, graphics: Option<SharedGraphics>) -> Self {
        Self {
            out,
            graphics,
            frame: Vec::new(),
        }
    }

    /// The image channel.
    pub fn graphics(&self) -> Option<&SharedGraphics> {
        self.graphics.as_ref()
    }

    fn send(&mut self, bytes: &[u8]) -> io::Result<()> {
        for piece in chunks(bytes) {
            self.out.write_all(piece)?;
        }
        self.out.flush()
    }
}

impl<W: Write> Write for GraphicsOutput<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.frame.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        let frame = std::mem::take(&mut self.frame);
        if frame.is_empty() {
            return self.out.flush();
        }
        let Some(graphics) = self.graphics.clone() else {
            return self.send(&frame);
        };
        let text = String::from_utf8_lossy(&frame);
        let mut whole = graphics.borrow_mut().prepare_frame(&text);
        whole.push_str(&graphics.borrow().transform_frame(&text));
        let sent = self.send(whole.as_bytes());
        if sent.is_err() {
            graphics.borrow_mut().report_write_failure();
        }
        sent
    }
}

/// What to do at one of the moments that follow a resize.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResizeStep {
    /// Take over the terminal's current size: [`apply_size`].
    ApplySize,
    /// Ask the terminal about its image support again (`probe(true)`): the size of a cell in
    /// pixels may have changed.
    ProbeGraphics,
    /// Place the logo's images again (`refresh_placements`).
    RefreshPlacements,
}

/// The timers a resize starts.
#[derive(Debug, Default)]
pub struct ResizeFlow {
    sizes: ResizeCoalescer,
    probe_at: Option<Instant>,
    /// The latest resize's pending placement refreshes, earliest first.
    placements_at: Vec<Instant>,
}

impl ResizeFlow {
    /// The terminal reported a resize. Returns whether to take over its size now; during a
    /// burst that happens at most once per interval, through [`poll`](Self::poll).
    /// `has_graphics` says whether there is an image channel to look after.
    pub fn notify(&mut self, now: Instant, has_graphics: bool) -> bool {
        if has_graphics {
            let after = |ms: u64| now + Duration::from_millis(ms);
            // A probe already on its way is not put off by further resizes; the placement
            // refreshes are, because they have to follow the last repaint.
            self.probe_at
                .get_or_insert(after(GRAPHICS_REPROBE_DELAY_MS));
            self.placements_at = KITTY_PLACEMENT_REFRESH_DELAYS_MS.map(after).to_vec();
        }
        self.sizes.request(now)
    }

    /// When [`poll`](Self::poll) next has something to do.
    pub fn next_deadline(&self) -> Option<Instant> {
        [
            self.sizes.next_deadline(),
            self.probe_at,
            self.placements_at.first().copied(),
        ]
        .into_iter()
        .flatten()
        .min()
    }

    /// The steps due at `now`, in the order their moments came.
    pub fn poll(&mut self, now: Instant) -> Vec<ResizeStep> {
        let mut steps = Vec::new();
        if let Some(at) = self.sizes.next_deadline().filter(|at| *at <= now)
            && self.sizes.on_deadline(now)
        {
            steps.push((at, ResizeStep::ApplySize));
        }
        if let Some(at) = self.probe_at.take_if(|at| *at <= now) {
            steps.push((at, ResizeStep::ProbeGraphics));
        }
        let due = self.placements_at.partition_point(|at| *at <= now);
        steps.extend(
            self.placements_at
                .drain(..due)
                .map(|at| (at, ResizeStep::RefreshPlacements)),
        );
        steps.sort_by_key(|(at, _)| *at);
        steps.into_iter().map(|(_, step)| step).collect()
    }
}

/// Takes over the terminal's size: the viewport the interface lays itself out for, and the
/// width the renderer writes for. Windows reports unusable sizes for a moment while a window
/// is maximised or restored; those keep the previous layout and leave the screen alone.
pub fn apply_size<W: Write>(
    renderer: &mut Renderer<W>,
    viewport: &mut State<TerminalViewport>,
    size: Option<Size>,
) {
    let (columns, rows) = (size.map(|size| size.columns), size.map(|size| size.rows));
    viewport.update(|current| advance_terminal_viewport(current, columns, rows, false));
    if !viewport.latest().unstable
        && let (Some(columns), Some(rows)) = (columns, rows)
    {
        renderer.resize(columns, rows);
    }
}

/// Gives the terminal back for good: the last frame stays, the modes are restored, and the
/// images sent for the logo are deleted from the terminal's memory.
pub fn shut_down<W: Write>(renderer: &mut Renderer<GraphicsOutput<W>>) -> io::Result<()> {
    let restored = renderer.shutdown();
    let deletions = renderer
        .writer()
        .graphics()
        .map(|graphics| graphics.borrow_mut().dispose())
        .unwrap_or_default();
    // A failure to delete them must not hide whether the terminal was restored.
    if !deletions.is_empty() {
        let _ = renderer.write_raw(&deletions);
    }
    restored
}

/// Makes a bug anywhere in the program end it the way the reference ends on an uncaught
/// error: the terminal is restored first, the error goes to standard error, the exit code is
/// 1. Only for the interactive application.
pub fn install_fatal_hook() {
    std::panic::set_hook(Box::new(|info| {
        sys::restore_terminal();
        let mut out = sys::Stdout;
        let _ = out.write_all(seq::EMERGENCY_RESTORE.as_bytes());
        let _ = out.flush();
        eprintln!("{info}");
        std::process::exit(1);
    }));
}

#[cfg(test)]
mod tests {
    use super::*;
    use ubume_core::shared::startup_logo_dimensions::LogoCellSize;
    use ubume_core::terminal::startup_graphics::{StartupGraphicsOptions, kitty_placeholder_row};
    use ubume_term::{Color, Frame, Line, RenderOptions, Style};
    use ubume_ui::layout::create_terminal_viewport;
    use ubume_ui::render::startup_graphic_row::image_color;

    const SIZE: LogoCellSize = LogoCellSize {
        columns: 4,
        rows: 2,
    };

    fn channel() -> SharedGraphics {
        Rc::new(RefCell::new(StartupGraphicsChannel::new(
            StartupGraphicsOptions::default(),
        )))
    }

    fn screen(graphics: &SharedGraphics) -> Renderer<GraphicsOutput<Vec<u8>>> {
        let out = GraphicsOutput::new(Vec::new(), Some(graphics.clone()));
        Renderer::new(out, RenderOptions::default(), 20, 10)
    }

    fn written(renderer: &mut Renderer<GraphicsOutput<Vec<u8>>>) -> String {
        String::from_utf8(std::mem::take(&mut renderer.writer().out)).expect("text")
    }

    fn logo_rows(id: u32) -> Vec<Line> {
        (0..SIZE.rows)
            .map(|row| {
                let mut line = Line::new();
                let color = Color::hex(&image_color(id)).expect("a color");
                let cells = kitty_placeholder_row(id, row, SIZE.columns).expect("a row");
                line.push(&cells, Style::fg(color));
                line
            })
            .collect()
    }

    fn show(renderer: &mut Renderer<GraphicsOutput<Vec<u8>>>, history: &[Line]) -> String {
        let frame = Frame::Main {
            generation: 1,
            history,
            live: &[Line::plain("live")],
            clear: None,
            at_once: false,
        };
        renderer.present(frame, Instant::now()).expect("written");
        written(renderer)
    }

    #[test]
    fn an_image_goes_out_ahead_of_the_frame_that_shows_it_and_is_deleted_at_the_end() {
        let graphics = channel();
        let mut renderer = screen(&graphics);
        renderer.start().expect("started");
        graphics
            .borrow_mut()
            .stage(0x0012_3456, vec![1, 2, 3], None, SIZE)
            .expect("staged");
        written(&mut renderer);
        let out = show(&mut renderer, &logo_rows(0x0012_3456));
        assert!(out.starts_with("\x1b_G"), "{out:?}");
        let frame = out.find(seq::SYNC_BEGIN).expect("a frame");
        assert!(!out[frame..].contains("\x1b_G"));
        shut_down(&mut renderer).expect("restored");
        let out = written(&mut renderer);
        let deletion = out.find("\x1b_Ga=d").expect("a deletion");
        assert!(out.find(seq::CURSOR_SHOW).expect("cursor shown") < deletion);
    }

    #[test]
    fn inline_tiles_take_the_place_of_their_cells() {
        let graphics = channel();
        let mut renderer = screen(&graphics);
        let tiles = vec!["<tile 0>".to_string(), "<tile 1>".to_string()];
        graphics
            .borrow_mut()
            .stage(7, vec![1], Some(tiles), SIZE)
            .expect("staged");
        let out = show(&mut renderer, &logo_rows(7));
        for tile in ["<tile 0>", "<tile 1>"] {
            assert!(out.contains(&format!("\x1b7{tile}\x1b8\x1b[4C")), "{out:?}");
        }
        assert!(!out.contains('\u{10EEEE}'));
    }

    struct Broken;

    impl Write for Broken {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::Error::other("gone"))
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_failed_write_falls_back_to_the_solid_logo() {
        let graphics = channel();
        let mut out = GraphicsOutput::new(Broken, Some(graphics.clone()));
        out.write_all(b"frame").expect("buffered");
        assert!(out.flush().is_err());
        assert_eq!(graphics.borrow().capabilities().raster_failed, Some(true));
    }

    #[test]
    fn a_burst_of_resizes_probes_once_and_refreshes_after_the_last() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let mut flow = ResizeFlow::default();
        assert!(flow.notify(at(0), true));
        assert!(!flow.notify(at(10), true));
        assert_eq!(flow.next_deadline(), Some(at(16)));
        assert_eq!(flow.poll(at(16)), [ResizeStep::ApplySize]);
        assert_eq!(
            flow.poll(at(32)),
            [],
            "the interval closes with nothing new"
        );
        assert!(flow.notify(at(40), true));
        assert_eq!(flow.poll(at(50)), [ResizeStep::ProbeGraphics]);
        assert_eq!(flow.poll(at(389)), []);
        assert_eq!(flow.poll(at(390)), [ResizeStep::RefreshPlacements]);
        assert_eq!(flow.next_deadline(), Some(at(1240)));
        assert_eq!(flow.poll(at(1240)), [ResizeStep::RefreshPlacements]);
        assert_eq!(flow.next_deadline(), None);

        // Without an image channel only the size matters.
        assert!(flow.notify(at(2000), false));
        assert_eq!(flow.poll(at(5000)), []);
        assert_eq!(flow.next_deadline(), None);
    }

    #[test]
    fn an_unusable_size_keeps_the_layout_and_the_screen() {
        let graphics = channel();
        let mut renderer = screen(&graphics);
        let mut viewport = State::new(create_terminal_viewport(Some(20), Some(10), None, false));
        show(&mut renderer, &[Line::plain("history")]);

        apply_size(&mut renderer, &mut viewport, None);
        assert!(viewport.commit());
        assert!(viewport.get().unstable);
        assert_eq!((viewport.get().cols, viewport.get().rows), (20, 10));
        let out = show(&mut renderer, &[Line::plain("history")]);
        assert!(!out.contains("\x1b[2J"), "{out:?}");

        let size = Size {
            columns: 30,
            rows: 10,
        };
        apply_size(&mut renderer, &mut viewport, Some(size));
        assert!(viewport.commit());
        assert_eq!((viewport.get().cols, viewport.get().layout_epoch), (30, 1));
        let out = show(&mut renderer, &[Line::plain("history")]);
        assert!(out.contains("\x1b[2J\x1b[3J\x1b[H"), "{out:?}");

        // The same size again changes nothing.
        apply_size(&mut renderer, &mut viewport, Some(size));
        assert!(!viewport.commit());
    }
}
