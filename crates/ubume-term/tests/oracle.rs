//! Where the renderer's rules come from: the running reference, watched in a pseudo-terminal
//! inside a throwaway home. `tests/skeleton.rs` asserts the same rules of our renderer.
//!
//! Runs only when `UBUME_TS_ORACLE` points at the frozen copy of the reference; otherwise the
//! test passes without doing anything. No provider is reachable from the sandbox: history is
//! made with `!echo` shell commands.
#![cfg(unix)]

use std::path::Path;
use std::time::Duration;

use ubume_testkit::{IsolatedEnv, PtySession, Screen, oracle_dir};

const WAIT: Duration = Duration::from_secs(30);
const CLEAR_VIEWPORT: &str = "\x1b[2J\x1b[H";
const CLEAR_TRANSCRIPT: &str = "\x1b[2J\x1b[3J\x1b[H";

fn shows(screen: &mut Screen, text: &str) -> bool {
    screen.viewport().iter().any(|row| row.contains(text))
}

fn count(rows: &[String], text: &str) -> usize {
    rows.iter().filter(|row| row.contains(text)).count()
}

/// The row of the composer's top border, which is the first row of its box.
fn composer_row(screen: &mut Screen) -> Option<usize> {
    screen
        .viewport()
        .iter()
        .position(|row| row.starts_with('╭'))
}

struct Reference {
    session: PtySession,
}

impl Reference {
    fn settle(&mut self) -> String {
        self.session.settle(Duration::from_millis(700));
        String::from_utf8_lossy(&self.session.take_output()).into_owned()
    }

    /// Waits until the composer is drawn and accepts keys.
    fn ready(&mut self) {
        self.session
            .wait_for("the composer", WAIT, |screen| shows(screen, "Ask Ubume"));
        self.session.settle(Duration::from_millis(1200));
        self.session.send(b"zq7x");
        self.session
            .wait_for("typed text to appear", WAIT, |screen| shows(screen, "zq7x"));
        self.session.send(b"\x15");
        self.session
            .wait_for("the composer to empty", WAIT, |screen| {
                shows(screen, "Ask Ubume")
            });
        self.settle();
    }

    /// Runs `!echo item-N` and waits for its finished row.
    fn add_item(&mut self, number: usize) {
        let command = format!("!echo item-{number}");
        self.session.send(command.as_bytes());
        self.session
            .wait_for("the command in the composer", WAIT, |screen| {
                shows(screen, &command)
            });
        self.session.send(b"\r");
        let finished = format!("Executed shell: echo item-{number} ");
        self.session
            .wait_for("the finished command", WAIT, |screen| {
                shows(screen, &finished) && shows(screen, "Ask Ubume")
            });
    }
}

#[test]
fn the_reference_follows_the_renderer_rules() {
    let Some(oracle) = oracle_dir() else { return };
    let env = IsolatedEnv::new();
    let node = env.root().join("bin/node");
    let launcher = oracle.join("bin/ubume.js");
    // Under a shell that has already printed two lines, as in a user's terminal.
    let script = r#"printf 'before-1\nbefore-2\n'; "$0" "$1""#;
    let args = [
        "-c",
        script,
        node.to_str().expect("UTF-8"),
        launcher.to_str().expect("UTF-8"),
    ];
    let session = PtySession::spawn_in(
        Path::new("/bin/sh"),
        &args,
        &env.vars(),
        Some(&env.project()),
        100,
        30,
    );
    let mut reference = Reference { session };
    reference.ready();

    // Startup: nothing is cleared. The first frame is one row shorter than the screen and is
    // drawn from the cursor down, so earlier output scrolls up into scrollback.
    let screen = reference.session.screen();
    assert_eq!(
        screen.scrollback_rows(),
        ["before-1", "before-2"],
        "{}",
        screen.describe()
    );
    assert_eq!(composer_row(screen), Some(25));
    assert_eq!(
        screen.cursor(),
        (29, 0),
        "the cursor rests on the line below the frame"
    );
    assert!(screen.cursor_hidden() && screen.bracketed_paste() && !screen.alternate_screen());

    // Finished rows are written once above the live region, which gives up padding rows to
    // them: nothing scrolls while it all fits, and the composer stays at the bottom.
    for number in 1..=3 {
        reference.add_item(number);
    }
    let written = reference.settle();
    assert!(!written.contains("\x1b[2J"), "appending never clears");
    let screen = reference.session.screen();
    assert_eq!(screen.scrollback_len(), 2);
    assert_eq!(composer_row(screen), Some(25));

    // Ctrl+L with few entries: the screen is cleared and rewritten; scrollback is left alone.
    reference.session.send(b"\x0c");
    let written = reference.settle();
    assert!(
        written.starts_with(CLEAR_VIEWPORT) && !written.contains("\x1b[3J"),
        "{written:?}"
    );
    let screen = reference.session.screen();
    assert_eq!(screen.scrollback_rows(), ["before-1", "before-2"]);
    assert_eq!(count(&screen.transcript(), "Executed shell: echo item-"), 3);

    // A height change clears nothing: the live region is redrawn where it stands.
    reference.session.resize(100, 20);
    let written = reference.settle();
    assert!(!written.contains("\x1b[2J"), "{written:?}");
    let screen = reference.session.screen();
    assert!(composer_row(screen).is_some(), "{}", screen.describe());
    assert_eq!(count(&screen.transcript(), "Executed shell: echo item-"), 3);
    reference.session.resize(100, 30);
    let written = reference.settle();
    assert!(!written.contains("\x1b[2J"), "{written:?}");

    // A width change clears the screen and scrollback and writes everything again for the
    // new width, in a single write.
    reference.session.resize(80, 30);
    reference
        .session
        .wait_for("the narrow composer", WAIT, |screen| {
            screen
                .viewport()
                .iter()
                .any(|row| row.starts_with('╭') && row.chars().count() == 80)
        });
    let written = reference.settle();
    assert_eq!(written.matches(CLEAR_TRANSCRIPT).count(), 1, "{written:?}");
    assert_eq!(written.matches("\x1b[2J").count(), 1);
    let screen = reference.session.screen();
    assert_eq!(screen.scrollback_len(), 0, "{}", screen.describe());
    assert_eq!(count(&screen.transcript(), "Executed shell: echo item-"), 3);
    assert_eq!((composer_row(screen), screen.cursor()), (Some(25), (29, 0)));

    // Ctrl+L above eight entries (the header counts as one): after a provisional frame,
    // scrollback is cleared too and the whole history is written again, once.
    for number in 4..=8 {
        reference.add_item(number);
    }
    reference.settle();
    assert!(
        reference.session.screen().scrollback_len() > 0,
        "history now overflows the screen"
    );
    reference.session.send(b"\x0c");
    let written = reference.settle();
    assert!(written.starts_with(CLEAR_VIEWPORT), "{written:?}");
    assert_eq!(written.matches(CLEAR_TRANSCRIPT).count(), 1, "{written:?}");
    let screen = reference.session.screen();
    let transcript = screen.transcript();
    for number in 1..=8 {
        assert_eq!(
            count(&transcript, &format!("Executed shell: echo item-{number} ")),
            1,
            "{}",
            screen.describe()
        );
    }

    // Quitting: the last frame stays on screen; the cursor is shown and paste mode is off.
    reference.session.send(b"\x11");
    assert_eq!(reference.session.wait_exit(WAIT), 0);
    let screen = reference.session.screen();
    assert!(!screen.cursor_hidden() && !screen.bracketed_paste() && !screen.alternate_screen());
    assert!(composer_row(screen).is_some(), "{}", screen.describe());
}
