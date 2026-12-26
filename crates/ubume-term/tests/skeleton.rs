//! The walking skeleton, run in a real pseudo-terminal: raw mode, input, signals, resize and
//! the renderer working together, judged by what a terminal ends up showing. The rules it
//! asserts are the ones `tests/oracle.rs` observes in the running reference.
#![cfg(unix)]

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use ubume_testkit::{PtySession, Screen};

const SKELETON: &str = env!("CARGO_BIN_EXE_term-skeleton");
const WAIT: Duration = Duration::from_secs(10);

fn start(columns: u16, rows: u16) -> PtySession {
    let mut session = PtySession::spawn(
        Path::new(SKELETON),
        &[],
        &[("TERM", "xterm-256color")],
        columns,
        rows,
    );
    let ready = format!("live t0 r0 {columns}x{rows}");
    session.wait_for("the first frame", WAIT, |screen| shows(screen, &ready));
    session
}

fn shows(screen: &mut Screen, text: &str) -> bool {
    screen.viewport().iter().any(|row| row.contains(text))
}

fn items(range: std::ops::RangeInclusive<usize>) -> Vec<String> {
    range
        .map(|number| format!("item {number}: alpha beta gamma"))
        .collect()
}

/// What the terminal holds for `history` rows followed by a live region ending in `live`,
/// on a screen `rows` tall: the live region is padded so it reaches the bottom.
fn frame(history: &[String], live: &[&str], rows: usize) -> Vec<String> {
    let filler = (rows - 1).saturating_sub(history.len() + live.len());
    let mut expected = history.to_vec();
    expected.extend(std::iter::repeat_n(String::new(), filler));
    expected.extend(live.iter().map(|row| (*row).to_string()));
    expected
}

#[test]
fn finished_items_scroll_into_scrollback_and_quitting_restores_the_terminal() {
    let mut session = start(30, 8);
    assert!(session.screen().cursor_hidden() && session.screen().bracketed_paste());
    assert_eq!(
        session.screen().transcript(),
        frame(&[], &["live t0 r0 30x8"], 8)
    );
    assert_eq!(
        session.screen().cursor(),
        (7, 0),
        "the live region reaches the last row but one"
    );

    // While history fits, it takes rows from the padding and nothing scrolls.
    session.send(b"aaa");
    session.wait_for("three items", WAIT, |screen| shows(screen, "item 3:"));
    assert_eq!(
        session.screen().transcript(),
        frame(&items(1..=3), &["live t0 r0 30x8"], 8)
    );
    assert_eq!(session.screen().scrollback_len(), 0);

    session.send(b"aaaaaaa");
    session.wait_for("ten items", WAIT, |screen| shows(screen, "item 10:"));
    session.send(b"tttttttttttt++");
    session.wait_for("the last tick", WAIT, |screen| {
        shows(screen, "live t12 r0") && shows(screen, "live row 3")
    });

    let live = ["live t12 r0 30x8", "live row 2", "live row 3"];
    assert_eq!(
        session.screen().transcript(),
        frame(&items(1..=10), &live, 8),
        "every row once, in order"
    );
    assert_eq!(
        session.screen().scrollback_len(),
        13 + 1 - 8,
        "rows above the screen are in native scrollback"
    );

    session.send(b"-q");
    assert_eq!(session.wait_exit(WAIT), 0);
    assert_eq!(
        session.screen().transcript(),
        frame(&items(1..=10), &live[..2], 8),
        "the last frame stays on screen"
    );
    let screen = session.screen();
    assert!(!screen.cursor_hidden() && !screen.bracketed_paste() && !screen.alternate_screen());
    // The live region shrank by a row after the screen had scrolled, so the frame now ends
    // one row above the bottom; the shell prompt goes on the line right below it.
    let viewport = screen.viewport();
    assert_eq!(screen.cursor(), (6, 0));
    assert_eq!(
        (viewport[5].as_str(), viewport[6].as_str()),
        ("live row 2", "")
    );
}

#[test]
fn a_width_change_lays_history_out_again_and_leaves_no_residue() {
    let mut session = start(30, 8);
    session.send(b"aaa");
    session.wait_for("three items", WAIT, |screen| shows(screen, "item 3:"));

    session.resize(16, 8);
    session.wait_for("the narrow layout", WAIT, |screen| {
        shows(screen, "live t0 r0 16x8")
    });
    session.settle(Duration::from_millis(100));
    let wrapped: Vec<String> = (1..=3)
        .flat_map(|number| [format!("item {number}: alpha"), "beta gamma".to_string()])
        .collect();
    assert_eq!(
        session.screen().transcript(),
        frame(&wrapped, &["live t0 r0 16x8"], 8)
    );

    session.resize(30, 8);
    session.wait_for("the wide layout", WAIT, |screen| {
        shows(screen, "live t0 r0 30x8")
    });
    session.settle(Duration::from_millis(100));
    assert_eq!(
        session.screen().transcript(),
        frame(&items(1..=3), &["live t0 r0 30x8"], 8)
    );
    assert_eq!(session.screen().scrollback_len(), 0);

    // A height change keeps history where it is and only redraws the live region, which
    // grows to reach the new bottom.
    session.resize(30, 12);
    session.wait_for("the taller screen", WAIT, |screen| {
        shows(screen, "live t0 r0 30x12")
    });
    session.settle(Duration::from_millis(100));
    assert_eq!(
        session.screen().transcript(),
        frame(&items(1..=3), &["live t0 r0 30x12"], 12)
    );
    assert_eq!(session.screen().cursor(), (11, 0));
}

#[test]
fn the_overlay_and_repaints_leave_the_transcript_intact() {
    let mut session = start(30, 8);
    session.send(b"aaa");
    session.wait_for("three items", WAIT, |screen| shows(screen, "item 3:"));

    session.send(b"o");
    session.wait_for("the overlay", WAIT, |screen| {
        screen.alternate_screen() && shows(screen, "overlay 30x8")
    });
    assert_eq!(
        session.screen().viewport()[..2],
        ["overlay 30x8", "press o to close"]
    );
    // An item that finishes behind the overlay shows up when it closes.
    session.send(b"ao");
    session.wait_for("the main screen", WAIT, |screen| {
        !screen.alternate_screen() && shows(screen, "item 4:")
    });
    assert_eq!(
        session.screen().transcript(),
        frame(&items(1..=4), &["live t0 r0 30x8"], 8)
    );

    // Ctrl+L on a short transcript repaints in place.
    session.send(b"\x0c");
    session.wait_for("the repaint", WAIT, |screen| shows(screen, "live t0 r1"));
    assert_eq!(
        session.screen().transcript(),
        frame(&items(1..=4), &["live t0 r1 30x8"], 8)
    );

    // On a long one it resets scrollback too, so no second copy is left above.
    session.send(b"aaaaaa\x0c");
    session.wait_for("the long repaint", WAIT, |screen| {
        shows(screen, "live t0 r2") && shows(screen, "item 10:")
    });
    session.settle(Duration::from_millis(100));
    assert_eq!(
        session.screen().transcript(),
        frame(&items(1..=10), &["live t0 r2 30x8"], 8)
    );

    // Clearing empties scrollback and the screen.
    session.send(b"c");
    session.wait_for("the cleared screen", WAIT, |screen| !shows(screen, "item"));
    assert_eq!(
        session.screen().transcript(),
        frame(&[], &["live t0 r2 30x8"], 8)
    );
    assert_eq!(session.screen().scrollback_len(), 0);
}

#[test]
fn a_termination_signal_restores_the_terminal() {
    let mut session = start(30, 8);
    session.send(b"o");
    session.wait_for("the overlay", WAIT, |screen| screen.alternate_screen());
    let pid = session.process_id().to_string();
    assert!(
        Command::new("/bin/kill")
            .args(["-TERM", &pid])
            .status()
            .expect("kill runs")
            .success()
    );
    assert_eq!(session.wait_exit(WAIT), 143);
    let screen = session.screen();
    assert!(!screen.cursor_hidden() && !screen.bracketed_paste() && !screen.alternate_screen());
}

#[test]
fn it_starts_below_the_shell_output_and_hands_back_a_cooked_terminal() {
    // Run under a shell, as a user would: output before, terminal settings checked after.
    let script = r#"echo before; "$0"; /bin/stty -a"#;
    let args = ["-c", script, SKELETON];
    let mut session = PtySession::spawn(
        Path::new("/bin/sh"),
        &args,
        &[("TERM", "xterm-256color")],
        100,
        30,
    );
    // The first frame is as tall as the screen allows, so what the shell printed scrolls
    // up out of view; it is not erased. The line break that does it can arrive after the rest.
    session.wait_for("the first frame", WAIT, |screen| {
        shows(screen, "live t0 r0 100x30") && screen.scrollback_len() > 0
    });
    let mut expected = vec!["before".to_string()];
    expected.extend(frame(&[], &["live t0 r0 100x30"], 30));
    assert_eq!(session.screen().transcript(), expected);
    assert_eq!(session.screen().scrollback_rows(), ["before"]);

    session.send(b"aq");
    assert_eq!(session.wait_exit(WAIT), 0);
    let output = String::from_utf8_lossy(&session.take_output()).into_owned();
    let settings: Vec<&str> = output
        .rsplit("live t0 r0")
        .next()
        .unwrap_or("")
        .split_whitespace()
        .collect();
    for flag in ["icanon", "isig", "iexten", "echo", "icrnl", "ixon"] {
        assert!(
            settings.contains(&flag),
            "{flag} is on again after exit; stty printed: {settings:?}"
        );
    }
    let transcript = session.screen().transcript();
    assert_eq!(transcript[..2], ["before", "item 1: alpha beta gamma"]);
    assert_eq!(transcript[29], "live t0 r0 100x30");
}

#[test]
fn another_program_gets_every_key_while_it_has_the_terminal() {
    let mut session = start(40, 8);
    // Twice: the reader has to let go again after it was resumed.
    for (round, text) in ["aaaqtto", "qqqq"].into_iter().enumerate() {
        session.send(b"e");
        session.wait_for("the program", WAIT, |screen| shows(screen, "program ready"));
        assert!(!session.screen().bracketed_paste() && !session.screen().cursor_hidden());
        for key in text.bytes() {
            session.send(&[key]);
            std::thread::sleep(Duration::from_millis(5));
        }
        session.send(b"\n");
        let item = format!("the program read {text}");
        session.wait_for("what it read", WAIT, |screen| shows(screen, &item));
        assert!(session.screen().bracketed_paste() && session.screen().cursor_hidden());
        let ticks = format!("live t{} r0", round + 1);
        session.send(b"t");
        session.wait_for("a key", WAIT, |screen| shows(screen, &ticks));
    }
    session.send(b"q");
    assert_eq!(session.wait_exit(WAIT), 0);
}
