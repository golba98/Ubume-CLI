//! The composer side by side with the reference's: each scenario types the same keys into the
//! reference application and this one, each in its own pseudo-terminal and throwaway home,
//! and compares the screens where they come to rest.
//!
//! These tests need the reference checkout and its runtime, so they run only when
//! `UBUME_TS_ORACLE` names it (see `differential.rs`).

use std::time::Duration;

use ubume_testkit::{IsolatedEnv, PtySession};

/// One step of a scenario.
enum Step {
    /// Bytes written at once, as one read of the keyboard.
    Send(&'static str),
}

/// A scenario: what is typed, at the given size.
struct Scenario {
    name: &'static str,
    columns: u16,
    rows: u16,
    steps: Vec<Step>,
}

fn start(of_reference: bool, oracle: &std::path::Path, scenario: &Scenario) -> PtySession {
    let env = IsolatedEnv::new();
    env.pick_high_level();
    let mut session = if of_reference {
        let node = env.root().join("bin").join("node");
        assert!(node.exists(), "node is needed to run the reference");
        let launcher = oracle.join("bin/ubume.js").display().to_string();
        PtySession::spawn_in(
            &node,
            &[launcher.as_str()],
            &env.vars(),
            Some(&env.project()),
            scenario.columns,
            scenario.rows,
        )
    } else {
        PtySession::spawn_in(
            std::path::Path::new(env!("CARGO_BIN_EXE_ubume")),
            &[],
            &env.vars(),
            Some(&env.project()),
            scenario.columns,
            scenario.rows,
        )
    };
    session.wait_for("the composer", Duration::from_secs(30), |screen| {
        screen.viewport().iter().any(|row| row.contains("v0.1.18"))
    });
    session.settle(Duration::from_millis(2500));
    // The environment must outlive the session.
    std::mem::forget(env);
    session
}

fn run(scenario: &Scenario) {
    let Some(oracle) = ubume_testkit::oracle_dir() else {
        return;
    };
    let screens = [true, false].map(|of_reference| {
        let mut session = start(of_reference, &oracle, scenario);
        for step in &scenario.steps {
            match step {
                Step::Send(text) => session.send(text.as_bytes()),
            }
            session.settle(Duration::from_millis(150));
        }
        session.settle(Duration::from_millis(2500));
        session.screen().grid()
    });
    let [want, got] = &screens;
    println!(
        "{} at {}x{}",
        scenario.name, scenario.columns, scenario.rows
    );
    for (want, got) in want.text().iter().zip(got.text()) {
        println!(
            "{want:<width$}|{got}",
            width = usize::from(scenario.columns)
        );
    }
    got.assert_looks_like(
        want,
        &format!(
            "{} at {}x{}",
            scenario.name, scenario.columns, scenario.rows
        ),
    );
}

fn typing(text: &'static str) -> Vec<Step> {
    vec![Step::Send(text)]
}

#[test]
fn a_short_draft_looks_the_same() {
    for (columns, rows) in [(100, 30), (60, 20)] {
        run(&Scenario {
            name: "a short draft",
            columns,
            rows,
            steps: typing("hello world"),
        });
    }
}

#[test]
fn a_draft_that_wraps_looks_the_same() {
    run(&Scenario {
        name: "a wrapped draft",
        columns: 100,
        rows: 30,
        steps: typing(
            "the quick brown fox jumps over the lazy dog and keeps on running through the field \
             while the sun goes down behind the hills and the long evening shadows stretch over \
             the grass and the road home",
        ),
    });
}

#[test]
fn a_draft_with_several_lines_looks_the_same() {
    run(&Scenario {
        name: "a multi-line draft",
        columns: 100,
        rows: 30,
        steps: vec![
            Step::Send("first line"),
            Step::Send("\x1b\r"),
            Step::Send("second line"),
            Step::Send("\x1b\r"),
            Step::Send("third line, with a cursor left of its end"),
            Step::Send("\x1b[D\x1b[D\x1b[D"),
        ],
    });
}

#[test]
fn the_command_list_looks_the_same() {
    for (columns, rows) in [(100, 30), (80, 24)] {
        run(&Scenario {
            name: "the command list",
            columns,
            rows,
            steps: typing("/mo"),
        });
    }
}

#[test]
fn the_exit_confirmation_looks_the_same() {
    run(&Scenario {
        name: "the exit confirmation",
        columns: 100,
        rows: 30,
        steps: typing("\x03"),
    });
}

#[test]
fn a_large_paste_becomes_a_label_in_both() {
    run(&Scenario {
        name: "a pasted label",
        columns: 100,
        rows: 30,
        steps: vec![
            Step::Send("see: "),
            Step::Send(
                "\x1b[200~line one of the paste\nline two of the paste\nline three of the paste\n\
                 line four of the paste\nline five of the paste\nline six of the paste\n\
                 line seven of the paste\nline eight of the paste\x1b[201~",
            ),
        ],
    });
}

#[test]
fn a_shell_draft_and_wide_characters_look_the_same() {
    run(&Scenario {
        name: "a shell draft",
        columns: 100,
        rows: 30,
        steps: typing("!ls -la"),
    });
    run(&Scenario {
        name: "wide characters",
        columns: 100,
        rows: 30,
        steps: typing("日本語 😀 mixed"),
    });
}

#[test]
fn history_search_looks_the_same() {
    run(&Scenario {
        name: "history search",
        columns: 100,
        rows: 30,
        steps: typing("\x12"),
    });
}

/// A paste past the chip threshold: both collapse it to a label, then more text follows.
#[test]
fn a_paste_past_the_threshold_becomes_a_chip_in_both() {
    let big: &'static str = Box::leak(
        format!(
            "\x1b[200~{}\x1b[201~",
            "a line of text that is pasted\n".repeat(60)
        )
        .into_boxed_str(),
    );
    run(&Scenario {
        name: "a paste chip",
        columns: 100,
        rows: 30,
        steps: vec![Step::Send("before "), Step::Send(big), Step::Send(" after")],
    });
    run(&Scenario {
        name: "a paste chip deleted",
        columns: 100,
        rows: 30,
        steps: vec![Step::Send(big), Step::Send("\x7f"), Step::Send("x")],
    });
}

/// Editing keys: kill to the start, word movement, undo.
#[test]
fn editing_keys_look_the_same() {
    run(&Scenario {
        name: "editing keys",
        columns: 100,
        rows: 30,
        steps: vec![
            Step::Send("one two three four"),
            Step::Send("\x1b[1;3D"),
            Step::Send("\x1b[1;3D"),
            Step::Send("XY"),
            Step::Send("\x15"),
            Step::Send("again"),
            Step::Send("\x1f"),
        ],
    });
}
