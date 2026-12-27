//! The saved-session overlays side by side with the reference's: each scenario seeds the same
//! chats and sessions of other tools into a throwaway home for the reference and for this
//! program, starts each in its own pseudo-terminal, types the same keys (opening each screen
//! by typing `/resume`), and compares the whole screen after every step.
//!
//! These tests need the reference checkout and its runtime, so they run only when
//! `UBUME_TS_ORACLE` names it (see `differential.rs`).
#![cfg(unix)]

mod app_overlays;
mod app_support;
mod overlays_sessions;

use std::time::Duration;

use ubume_core::{Env, Host, Platform};
use ubume_testkit::{IsolatedEnv, PtySession};

fn host_of(env: &IsolatedEnv) -> Host {
    let pairs: Vec<(String, String)> = env
        .vars()
        .into_iter()
        .map(|(name, value)| (name.to_string(), value.to_string()))
        .collect();
    Host::new(
        Platform::current(),
        Env::from_pairs(Platform::current(), pairs),
        &env.home().display().to_string(),
        &env.project().display().to_string(),
    )
}

fn start(
    of_reference: bool,
    oracle: &std::path::Path,
    columns: u16,
    rows: u16,
) -> (PtySession, IsolatedEnv) {
    let env = IsolatedEnv::new();
    env.pick_high_level();
    overlays_sessions::seed_elsewhere(&host_of(&env));
    let vars = env.vars();
    let mut session = if of_reference {
        let node = env.root().join("bin").join("node");
        assert!(node.exists(), "node is needed to run the reference");
        let launcher = oracle.join("bin/ubume.js").display().to_string();
        PtySession::spawn_in(
            &node,
            &[launcher.as_str(), "--no-clear"],
            &vars,
            Some(&env.project()),
            columns,
            rows,
        )
    } else {
        PtySession::spawn_in(
            std::path::Path::new(env!("CARGO_BIN_EXE_ubume")),
            &["--no-clear"],
            &vars,
            Some(&env.project()),
            columns,
            rows,
        )
    };
    session.wait_for("the start-up screen", Duration::from_secs(30), |screen| {
        screen.viewport().iter().any(|row| row.contains("v0.1.18"))
    });
    session.settle(Duration::from_millis(2500));
    (session, env)
}

/// Types `steps` into both programs, comparing the screens after each one. Returns how many
/// screens were compared.
fn run(name: &str, columns: u16, rows: u16, steps: &[&str]) -> usize {
    let Some(oracle) = ubume_testkit::oracle_dir() else {
        return 0;
    };
    let (mut want, _want_env) = start(true, &oracle, columns, rows);
    let (mut got, _got_env) = start(false, &oracle, columns, rows);
    let mut compared = 0;
    for (index, step) in steps.iter().enumerate() {
        for session in [&mut want, &mut got] {
            session.send(step.as_bytes());
            session.settle(Duration::from_millis(if *step == "\r" {
                1200
            } else {
                500
            }));
            // On a busy computer the list may take longer than that to be read.
            session.wait_for("the list of sessions", Duration::from_secs(30), |screen| {
                !screen
                    .viewport()
                    .iter()
                    .any(|row| row.contains("Loading saved sessions"))
            });
        }
        let label = format!("{name} at {columns}x{rows} after step {index} ({step:?})");
        println!("{label}");
        want.settle_alike(&mut got, Duration::from_secs(10));
        let (left, right) = (want.screen().grid(), got.screen().grid());
        for (want, got) in left.text().iter().zip(right.text()) {
            println!("{want:<100}|{got}");
        }
        right.assert_looks_like(&left, &label);
        compared += 1;
    }
    compared
}

fn both_sizes(name: &str, steps: &[&str]) {
    let mut compared = 0;
    for (columns, rows) in [(100, 30), (80, 24)] {
        compared += run(name, columns, rows, steps);
    }
    if compared > 0 {
        println!("{name}: {compared} screens compared");
    }
}

/// `text` as separate keys, since each is a read of its own.
const TYPE_RESUME: [&str; 2] = ["/resume", "\r"];

#[test]
fn the_picker_and_its_keys_look_the_same() {
    let mut steps: Vec<&str> = TYPE_RESUME.to_vec();
    steps.extend([
        "\x1b[B", "\x1b[B", "\x1b[A", "\x1b[C", "\x1b[C", "\x1b[D", "3", "1", "a", "a",
    ]);
    both_sizes("resume picker", &steps);
}

#[test]
fn searching_the_picker_looks_the_same() {
    let mut steps: Vec<&str> = TYPE_RESUME.to_vec();
    steps.extend(["/", "p", "a", "r", "s", "\r", "\x1b[B", "/", "z", "z", "\r"]);
    both_sizes("resume picker search", &steps);
}

#[test]
fn closing_the_picker_looks_the_same() {
    let mut steps: Vec<&str> = TYPE_RESUME.to_vec();
    steps.push("\x1b");
    both_sizes("closing the picker", &steps);
}

#[test]
fn the_viewer_of_a_session_of_another_tool_looks_the_same() {
    let mut steps: Vec<&str> = TYPE_RESUME.to_vec();
    steps.extend([
        "a", "/", "f", "a", "i", "l", "i", "n", "g", "\r", "\r", "\x1b[B", "\r", "e", "e", "/",
        "s", "e", "m", "i", "\r",
    ]);
    both_sizes("external viewer", &steps);
}

#[test]
fn leaving_the_viewer_of_a_session_of_another_tool_looks_the_same() {
    let mut steps: Vec<&str> = TYPE_RESUME.to_vec();
    steps.extend([
        "a", "/", "f", "a", "i", "l", "i", "n", "g", "\r", "\r", "\x1b", "\x1b",
    ]);
    both_sizes("leaving the external viewer", &steps);
}

#[test]
fn the_viewer_of_a_saved_chat_and_the_workspace_prompt_look_the_same() {
    let mut steps: Vec<&str> = TYPE_RESUME.to_vec();
    steps.extend([
        "a", "/", "c", "o", "n", "f", "i", "g", "\r", "\r", "\x1b[B", "\x1b[B", "c", "/", "n", "o",
        "\r", "\x7f", "\x1b", "c", "/", "\r", "n", "o", "p", "e", "\r", "\x1b", "\x1b",
    ]);
    both_sizes("saved viewer and workspace prompt", &steps);
}

/// An escape that changes no screen (here it clears a search) leaves the keys with the panel,
/// because the application focuses its target again after every render of its own.
#[test]
fn an_escape_that_changes_no_screen_keeps_the_keys_with_the_panel() {
    let mut steps: Vec<&str> = TYPE_RESUME.to_vec();
    steps.extend(["/", "z", "\x1b", "/", "p", "a"]);
    both_sizes("escape keeps the keys", &steps);
}
