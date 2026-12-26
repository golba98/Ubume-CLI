//! The renderer's write table, asserted two ways: the exact bytes of each operation, and the
//! screen and scrollback a terminal ends up with.

use std::time::{Duration, Instant};

use ubume_term::chunk::{CHUNK_SIZE, chunk_end, chunks};
use ubume_term::{Clear, Color, ColorDepth, Frame, Line, RenderOptions, Renderer, Run, Style};
use ubume_testkit::Screen;

const COLUMNS: u16 = 20;
const ROWS: u16 = 6;

fn lines(texts: &[&str]) -> Vec<Line> {
    texts.iter().map(|text| Line::plain(*text)).collect()
}

fn strings(texts: &[&str]) -> Vec<String> {
    texts.iter().map(|text| (*text).to_string()).collect()
}

struct Harness {
    renderer: Renderer<Vec<u8>>,
    screen: Screen,
    now: Instant,
}

impl Harness {
    fn new() -> Self {
        Self::with(RenderOptions::default())
    }

    fn with(options: RenderOptions) -> Self {
        Self {
            renderer: Renderer::new(Vec::new(), options, COLUMNS, ROWS),
            screen: Screen::new(COLUMNS, ROWS),
            now: Instant::now(),
        }
    }

    /// Bytes written since the last call, also applied to the emulated terminal.
    fn take(&mut self) -> String {
        let bytes = std::mem::take(self.renderer.writer());
        self.screen.feed(&bytes);
        String::from_utf8(bytes).expect("the renderer writes UTF-8")
    }

    fn advance(&mut self, ms: u64) {
        self.now += Duration::from_millis(ms);
    }

    fn main(&mut self, generation: u64, history: &[&str], live: &[&str]) -> String {
        self.main_clear(generation, history, live, None)
    }

    fn main_clear(
        &mut self,
        generation: u64,
        history: &[&str],
        live: &[&str],
        clear: Option<Clear>,
    ) -> String {
        let (history, live) = (lines(history), lines(live));
        let frame = Frame::Main {
            generation,
            history: &history,
            live: &live,
            clear,
            at_once: false,
        };
        self.renderer
            .present(frame, self.now)
            .expect("writes to memory");
        // Step past the throttle so each call in a test is its own frame unless a test
        // deliberately presents twice without advancing.
        let written = self.take();
        self.advance(100);
        written
    }

    fn overlay(&mut self, rows: &[&str]) -> String {
        let rows = lines(rows);
        self.renderer
            .present(Frame::Overlay { rows: &rows }, self.now)
            .expect("writes to memory");
        let written = self.take();
        self.advance(100);
        written
    }
}

#[test]
fn each_operation_writes_exactly_its_row_of_the_table() {
    let mut harness = Harness::new();
    harness.renderer.start().unwrap();
    assert_eq!(
        harness.take(),
        "\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1006l\x1b[?1015l\x1b[?2004h\x1b[?25l",
        "start: native scrolling, bracketed paste, hidden cursor"
    );

    // The first frame is written from the cursor down, clearing nothing.
    assert_eq!(
        harness.main(1, &["h1"], &["L1", "L2"]),
        "\x1b[?2026h\rh1\x1b[K\r\nL1\x1b[K\r\nL2\x1b[K\r\n\x1b[?2026l"
    );
    // Live redraw: back up over the live rows and rewrite them.
    assert_eq!(
        harness.main(1, &["h1"], &["L1", "changed"]),
        "\x1b[?2026h\x1b[2A\rL1\x1b[K\r\nchanged\x1b[K\r\n\x1b[?2026l"
    );
    // A shorter live region erases what the longer one left below.
    assert_eq!(
        harness.main(1, &["h1"], &["only"]),
        "\x1b[?2026h\x1b[2A\ronly\x1b[K\r\n\x1b[J\x1b[?2026l"
    );
    // Append: the new history row takes the live region's place, live rows follow it.
    assert_eq!(
        harness.main(1, &["h1", "h2"], &["only"]),
        "\x1b[?2026h\x1b[1A\rh2\x1b[K\r\nonly\x1b[K\r\n\x1b[?2026l"
    );
    // An unchanged frame writes nothing.
    assert_eq!(harness.main(1, &["h1", "h2"], &["only"]), "");
    // Ctrl+L on a short transcript: viewport clear, then everything again.
    assert_eq!(
        harness.main_clear(1, &["h1", "h2"], &["only"], Some(Clear::Viewport)),
        "\x1b[?2026h\x1b[2J\x1b[Hh1\x1b[K\r\nh2\x1b[K\r\nonly\x1b[K\r\n\x1b[?2026l"
    );
    // Overlay enter, redraw, and a redraw with fewer rows.
    assert_eq!(
        harness.overlay(&["O1", "O2", "O3"]),
        "\x1b[?2026h\x1b[?1049h\x1b[2J\x1b[HO1\x1b[K\r\nO2\x1b[K\r\nO3\x1b[K\x1b[?2026l"
    );
    assert_eq!(
        harness.overlay(&["O1", "new", "O3"]),
        "\x1b[?2026h\x1b[HO1\x1b[K\r\nnew\x1b[K\r\nO3\x1b[K\x1b[?2026l"
    );
    assert_eq!(
        harness.overlay(&["O1"]),
        "\x1b[?2026h\x1b[HO1\x1b[K\r\n\x1b[J\x1b[?2026l"
    );
    // Overlay exit with a history row that arrived meanwhile.
    assert_eq!(
        harness.main(1, &["h1", "h2", "h3"], &["only"]),
        "\x1b[?2026h\x1b[?1049l\x1b[1A\rh3\x1b[K\r\nonly\x1b[K\r\n\x1b[?2026l"
    );
    harness.renderer.shutdown().unwrap();
    assert_eq!(
        harness.take(),
        "\x1b[?25h\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1006l\x1b[?1015l\x1b[?2004l",
        "shutdown: cursor shown, modes restored, last frame left in place"
    );
}

#[test]
fn history_is_written_once_and_scrolls_into_native_scrollback() {
    let mut harness = Harness::new();
    harness.main(1, &["h1", "h2"], &["L1", "L2"]);
    assert_eq!(
        harness.screen.viewport()[..4],
        strings(&["h1", "h2", "L1", "L2"])
    );
    assert_eq!(
        harness.screen.cursor(),
        (4, 0),
        "the cursor rests on the line below the frame"
    );

    harness.main(1, &["h1", "h2", "h3", "h4", "h5"], &["L1", "L2"]);
    assert_eq!(
        harness.screen.transcript(),
        strings(&["h1", "h2", "h3", "h4", "h5", "L1", "L2"])
    );
    assert_eq!(
        harness.screen.scrollback_len(),
        2,
        "seven rows and the cursor line on a six-row screen"
    );
    assert_eq!(
        harness.screen.viewport(),
        strings(&["h3", "h4", "h5", "L1", "L2", ""])
    );

    // The live region is replaced in place; history above it is untouched.
    harness.main(1, &["h1", "h2", "h3", "h4", "h5"], &["one"]);
    assert_eq!(
        harness.screen.transcript(),
        strings(&["h1", "h2", "h3", "h4", "h5", "one"])
    );
    harness.main(1, &["h1", "h2", "h3", "h4", "h5"], &["a", "b", "c"]);
    assert_eq!(
        harness.screen.transcript(),
        strings(&["h1", "h2", "h3", "h4", "h5", "a", "b", "c"])
    );
}

#[test]
fn a_new_generation_clears_scrollback_and_writes_history_again() {
    let mut harness = Harness::new();
    harness.main(
        1,
        &["a1", "a2", "a3", "a4", "a5", "a6", "a7", "a8"],
        &["live"],
    );
    assert_eq!(harness.screen.scrollback_len(), 4);

    // The same content laid out again, as after a width change.
    harness.main(2, &["b1", "b2", "b3"], &["live"]);
    assert_eq!(
        harness.screen.transcript(),
        strings(&["b1", "b2", "b3", "live"]),
        "nothing of the old layout remains"
    );
    assert_eq!(harness.screen.scrollback_len(), 0);
    assert_eq!(harness.renderer.written(), 3);
}

#[test]
fn overlays_use_the_alternate_screen_and_leave_the_transcript_intact() {
    let mut harness = Harness::new();
    harness.main(1, &["h1", "h2"], &["L1"]);
    harness.overlay(&["picker", "  one", "  two"]);
    assert!(harness.screen.alternate_screen());
    assert_eq!(
        harness.screen.viewport()[..3],
        strings(&["picker", "  one", "  two"])
    );

    harness.overlay(&["picker"]);
    assert_eq!(
        harness.screen.viewport(),
        strings(&["picker", "", "", "", "", ""]),
        "a shorter overlay erases the rest"
    );

    // Rows that finished while the overlay was open are caught up on exit.
    harness.main(1, &["h1", "h2", "h3"], &["L1"]);
    assert!(!harness.screen.alternate_screen());
    assert_eq!(
        harness.screen.transcript(),
        strings(&["h1", "h2", "h3", "L1"])
    );
}

#[test]
fn an_overlay_as_tall_as_the_screen_does_not_scroll() {
    let mut harness = Harness::new();
    let rows = ["r1", "r2", "r3", "r4", "r5", "r6", "beyond the screen"];
    harness.overlay(&rows);
    assert_eq!(harness.screen.viewport(), strings(&rows[..6]));
}

#[test]
fn live_redraws_are_throttled_and_appends_are_not() {
    let mut harness = Harness::new();
    harness.main(1, &["h1"], &["tick 0"]);

    // Two redraws 10 ms apart: the first goes out, the second waits.
    let first = lines(&["tick 1"]);
    let second = lines(&["tick 2"]);
    let third = lines(&["tick 3"]);
    let history = lines(&["h1"]);
    let start = harness.now;
    let frame = |live| Frame::Main {
        generation: 1,
        history: &history,
        live,
        clear: None,
        at_once: false,
    };
    harness.renderer.present(frame(&first), start).unwrap();
    assert!(harness.take().contains("tick 1"));
    harness
        .renderer
        .present(frame(&second), start + Duration::from_millis(10))
        .unwrap();
    harness
        .renderer
        .present(frame(&third), start + Duration::from_millis(20))
        .unwrap();
    assert_eq!(harness.take(), "", "held back by the throttle");
    assert_eq!(
        harness.renderer.next_deadline(),
        Some(start + Duration::from_millis(34))
    );

    harness
        .renderer
        .on_deadline(start + Duration::from_millis(33))
        .unwrap();
    assert_eq!(harness.take(), "", "not due yet");
    harness
        .renderer
        .on_deadline(start + Duration::from_millis(34))
        .unwrap();
    let written = harness.take();
    assert!(
        written.contains("tick 3") && !written.contains("tick 2"),
        "only the latest frame is drawn"
    );
    assert_eq!(harness.renderer.next_deadline(), None);

    // New history inside the throttle window is written at once.
    let more = lines(&["h1", "h2"]);
    let frame = Frame::Main {
        generation: 1,
        history: &more,
        live: &third,
        clear: None,
        at_once: false,
    };
    harness
        .renderer
        .present(frame, start + Duration::from_millis(35))
        .unwrap();
    assert!(harness.take().contains("h2"));
    assert_eq!(
        harness.screen.transcript(),
        strings(&["h1", "h2", "tick 3"])
    );
}

#[test]
fn what_asks_to_be_written_at_once_does_not_wait_for_a_spinner() {
    let mut harness = Harness::new();
    harness.main(1, &["h1"], &["spin 0"]);
    let history = lines(&["h1"]);
    let start = harness.now;
    let mut present = |text: &str, ms, at_once| {
        let live = lines(&[text]);
        let frame = Frame::Main {
            generation: 1,
            history: &history,
            live: &live,
            clear: None,
            at_once,
        };
        let now = start + Duration::from_millis(ms);
        harness.renderer.present(frame, now).unwrap();
        (harness.take(), harness.renderer.next_deadline())
    };

    assert!(present("spin 1", 0, false).0.contains("spin 1"));
    assert!(
        present("text 1", 5, true).0.contains("text 1"),
        "text goes out while the throttle is closed"
    );
    assert!(
        present("text 2", 6, true).0.contains("text 2"),
        "every time"
    );
    let due = Some(start + Duration::from_millis(34));
    assert_eq!(
        present("spin 2", 10, false),
        (String::new(), due),
        "text neither opens the throttle nor keeps it closed for longer"
    );
    let (written, deadline) = present("text 3", 12, true);
    assert!(written.contains("text 3") && !written.contains("spin 2"));
    assert_eq!(deadline, None, "nothing older is written after it");
    assert!(present("spin 3", 34, false).0.contains("spin 3"));
}

#[test]
fn a_held_back_redraw_does_not_hold_back_the_next_one() {
    let mut harness = Harness::new();
    harness.main(1, &[], &["tick 0"]);
    let start = harness.now;
    let at = |ms| start + Duration::from_millis(ms);
    let (first, second, third) = (lines(&["tick 1"]), lines(&["tick 2"]), lines(&["tick 3"]));
    let frame = |live| Frame::Main {
        generation: 1,
        history: &[],
        live,
        clear: None,
        at_once: false,
    };
    harness.renderer.present(frame(&first), at(0)).unwrap();
    harness.renderer.present(frame(&second), at(10)).unwrap();
    harness.take();
    harness.renderer.on_deadline(at(34)).unwrap();
    assert!(harness.take().contains("tick 2"));
    harness.renderer.present(frame(&third), at(36)).unwrap();
    assert!(harness.take().contains("tick 3"));
}

#[test]
fn shutdown_draws_a_held_back_frame_and_restores_the_terminal() {
    let mut harness = Harness::new();
    harness.renderer.start().unwrap();
    harness.main(1, &["h1"], &["working"]);
    let history = lines(&["h1"]);
    let start = harness.now;
    let frame = |live| Frame::Main {
        generation: 1,
        history: &history,
        live,
        clear: None,
        at_once: false,
    };
    let (a, b) = (lines(&["almost"]), lines(&["done"]));
    harness.renderer.present(frame(&a), start).unwrap();
    harness
        .renderer
        .present(frame(&b), start + Duration::from_millis(5))
        .unwrap();
    harness.take();
    assert!(harness.screen.cursor_hidden() && harness.screen.bracketed_paste());

    harness.renderer.shutdown().unwrap();
    harness.take();
    assert_eq!(
        harness.screen.transcript(),
        strings(&["h1", "done"]),
        "the final state is on screen"
    );
    assert_eq!(
        harness.screen.cursor(),
        (2, 0),
        "the shell prompt lands below the last frame"
    );
    assert!(!harness.screen.cursor_hidden() && !harness.screen.bracketed_paste());
}

#[test]
fn rows_never_wrap_and_full_width_rows_are_not_erased_past() {
    let mut harness = Harness::new();
    let exact = "x".repeat(usize::from(COLUMNS));
    let too_wide = format!("{}OVERFLOW", "y".repeat(usize::from(COLUMNS)));
    let wide_glyphs = "漢".repeat(15);
    let written = harness.main(1, &[], &[&exact, &too_wide, &wide_glyphs]);
    assert!(
        written.contains(&format!("{exact}\r\n")),
        "no erase-line after a full-width row"
    );
    assert!(!written.contains("OVERFLOW"));
    assert_eq!(
        harness.screen.viewport()[..3],
        [exact, "y".repeat(20), "漢".repeat(10)]
    );
    assert_eq!(harness.screen.cursor(), (3, 0), "three rows, none wrapped");
}

#[test]
fn styles_are_encoded_per_run_and_dropped_without_color() {
    let line = Line {
        runs: vec![
            Run {
                text: "bold".into(),
                style: Style {
                    bold: true,
                    fg: Color::hex("#7dcfff"),
                    ..Style::PLAIN
                },
            },
            Run {
                text: " plain".into(),
                style: Style::PLAIN,
            },
        ],
    };
    for (depth, want) in [
        (
            ColorDepth::TrueColor,
            "\x1b[38;2;125;207;255;1mbold\x1b[0m plain\x1b[K\r\n",
        ),
        (
            ColorDepth::Ansi256,
            "\x1b[38;5;117;1mbold\x1b[0m plain\x1b[K\r\n",
        ),
        (ColorDepth::None, "bold plain\x1b[K\r\n"),
    ] {
        let mut harness = Harness::with(RenderOptions {
            depth,
            synchronized: false,
            ..RenderOptions::default()
        });
        let live = [line.clone()];
        let frame = Frame::Main {
            generation: 1,
            history: &[],
            live: &live,
            clear: Some(Clear::Viewport),
            at_once: false,
        };
        harness.renderer.present(frame, harness.now).unwrap();
        assert_eq!(harness.take(), format!("\x1b[2J\x1b[H{want}"), "{depth:?}");
    }
}

#[test]
fn kitty_keyboard_is_pushed_on_start_and_popped_on_shutdown() {
    let mut harness = Harness::with(RenderOptions {
        kitty_keyboard: true,
        ..RenderOptions::default()
    });
    harness.renderer.start().unwrap();
    assert!(harness.take().contains("\x1b[>1u"));
    harness.renderer.shutdown().unwrap();
    assert!(harness.take().starts_with("\x1b[<u"));
}

#[test]
fn large_frames_split_only_at_line_boundaries_outside_escapes() {
    let row = format!("\x1b[38;2;1;2;3m{}\x1b[0m\x1b[K\r\n", "z".repeat(60));
    let mut frame = String::from("\x1b[?2026h\x1b]0;a title\x07");
    while frame.len() < 100_000 {
        frame.push_str(&row);
    }
    let pieces = chunks(frame.as_bytes());
    assert!(pieces.len() > 5);
    assert_eq!(
        pieces.concat(),
        frame.as_bytes(),
        "nothing lost or reordered"
    );
    for piece in &pieces[..pieces.len() - 1] {
        assert!(piece.ends_with(b"\n"), "each piece ends on a line boundary");
        // The cut is the last line boundary seen when the limit is crossed, so a piece is
        // within one row of the target size.
        assert!(
            piece.len().abs_diff(CHUNK_SIZE) < row.len(),
            "piece of {} bytes",
            piece.len()
        );
    }

    // A control string longer than the limit is never cut.
    let osc = format!("\x1b]52;c;{}\x1b\\tail\nnext\n", "A".repeat(20_000));
    assert_eq!(
        chunk_end(osc.as_bytes(), 0, CHUNK_SIZE),
        osc.find("next").unwrap()
    );
    // Image payloads go out whole.
    let image = format!("\x1b_Gf=100;{}\x1b\\\n", "B".repeat(50_000));
    assert_eq!(chunks(image.as_bytes()).len(), 1);
    // Small frames are a single write.
    assert_eq!(chunks(b"small\n").len(), 1);
}

#[test]
fn startup_draws_below_what_the_shell_left_and_keeps_it() {
    let mut harness = Harness::new();
    harness.screen.feed(b"$ ls\r\nCargo.toml\r\n$ ubume\r\n");
    harness.main(1, &["h1"], &["L1"]);
    assert_eq!(
        harness.screen.transcript(),
        strings(&["$ ls", "Cargo.toml", "$ ubume", "h1", "L1"])
    );

    // Later frames keep building below it, and it scrolls away like any other output.
    harness.main(1, &["h1", "h2", "h3"], &["L1"]);
    assert_eq!(
        harness.screen.transcript(),
        strings(&["$ ls", "Cargo.toml", "$ ubume", "h1", "h2", "h3", "L1"])
    );
    assert_eq!(harness.screen.scrollback_len(), 2);
}

#[test]
fn a_width_change_forces_a_full_repaint_of_either_screen() {
    let mut harness = Harness::new();
    harness.main(1, &["h1", "h2"], &["L1"]);
    harness.renderer.resize(COLUMNS - 5, ROWS);
    harness.screen.resize(COLUMNS - 5, ROWS);
    // Same generation, but the terminal has re-wrapped the screen: clear and write it all.
    let written = harness.main(1, &["h1", "h2"], &["L1"]);
    assert!(
        written.starts_with("\x1b[?2026h\x1b[2J\x1b[3J\x1b[Hh1"),
        "{written:?}"
    );
    assert_eq!(harness.screen.transcript(), strings(&["h1", "h2", "L1"]));

    // A height change alone leaves the main screen as it is.
    harness.renderer.resize(COLUMNS - 5, ROWS + 2);
    harness.screen.resize(COLUMNS - 5, ROWS + 2);
    assert_eq!(harness.main(1, &["h1", "h2"], &["L1"]), "");

    harness.overlay(&["O1", "O2"]);
    harness.renderer.resize(COLUMNS, ROWS);
    harness.screen.resize(COLUMNS, ROWS);
    assert_eq!(
        harness.overlay(&["O1", "O2"]),
        "\x1b[?2026h\x1b[2J\x1b[HO1\x1b[K\r\nO2\x1b[K\x1b[?2026l",
        "an unchanged overlay is still redrawn after a resize"
    );
    // Back on the main screen the width has changed since it was drawn.
    let written = harness.main(1, &["h1", "h2"], &["L1"]);
    assert!(
        written.starts_with("\x1b[?2026h\x1b[?1049l\x1b[2J\x1b[3J\x1b[H"),
        "{written:?}"
    );
}

#[test]
fn resuming_after_another_program_repaints_everything() {
    let mut harness = Harness::new();
    harness.renderer.start().unwrap();
    harness.main(1, &["h1", "h2"], &["L1"]);
    harness.renderer.suspend().unwrap();
    harness.take();
    harness
        .screen
        .feed(b"output from an editor\r\nmore of it\r\n");
    harness.renderer.resume().unwrap();
    harness.main(1, &["h1", "h2"], &["L1"]);
    assert_eq!(harness.screen.transcript(), strings(&["h1", "h2", "L1"]));
    assert!(harness.screen.cursor_hidden() && harness.screen.bracketed_paste());
}
