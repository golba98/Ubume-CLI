//! The routing screens side by side with the reference's: each scenario types the same keys
//! into the reference application and this one, each in its own pseudo-terminal and throwaway
//! home with the same saved files, and compares the screens after every step.
//!
//! These tests need the reference checkout and its runtime, so they run only when
//! `UBUME_TS_ORACLE` names it. The provider setup prompt is not here: the reference opens it
//! only for a launch that no key sends, so no typing reaches it (the replay of its screens
//! is in `overlays_routing_screens.rs`).

mod app_models;
mod app_overlays;
mod app_support;
mod intended;
mod overlays_routing;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use overlays_routing::Setup;
use ubume_testkit::{IsolatedEnv, PtySession};

/// How many screens were compared, over every scenario of the run.
static COMPARED: AtomicUsize = AtomicUsize::new(0);

const DOWN: &str = "\x1b[B";
const RIGHT: &str = "\x1b[C";
const LEFT: &str = "\x1b[D";
const ENTER: &str = "\r";
const ESC: &str = "\x1b";

fn start(
    of_reference: bool,
    oracle: &std::path::Path,
    setup: &Setup,
    size: (u16, u16),
) -> PtySession {
    let mut env = IsolatedEnv::new();
    overlays_routing::prepare(&mut env, setup);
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
            size.0,
            size.1,
        )
    } else {
        PtySession::spawn_in(
            std::path::Path::new(env!("CARGO_BIN_EXE_ubume")),
            &[],
            &env.vars(),
            Some(&env.project()),
            size.0,
            size.1,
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

/// Types `command` and Enter, the way a person does: the text, a pause, then Enter alone.
fn command(command: &'static str) -> Vec<&'static str> {
    vec![command, ENTER]
}

/// Runs `keys` in both programs at both sizes, comparing the screens after each one.
fn run(name: &str, setup: &Setup, keys: &[&'static str]) {
    let Some(oracle) = ubume_testkit::oracle_dir() else {
        return;
    };
    for size in [(100, 30), (80, 24)] {
        let mut reference = start(true, &oracle, setup, size);
        let mut port = start(false, &oracle, setup, size);
        for (index, key) in keys.iter().enumerate() {
            for session in [&mut reference, &mut port] {
                session.send(key.as_bytes());
                session.settle(Duration::from_millis(400));
            }
            reference.settle_alike(&mut port, Duration::from_secs(10));
            let mut want = reference.screen().grid();
            let mut got = port.screen().grid();
            on_purpose(&mut want, &mut got);
            let label = format!(
                "{name} at {}x{} after key {index} ({key:?})",
                size.0, size.1
            );
            println!("{label}");
            if std::env::var_os("SHOW").is_some() {
                println!(
                    "{}\n--- got\n{}",
                    want.text().join("\n"),
                    got.text().join("\n")
                );
            }
            got.assert_looks_like(&want, &label);
            COMPARED.fetch_add(1, Ordering::SeqCst);
        }
        reference.settle(Duration::from_millis(1500));
        port.settle(Duration::from_millis(1500));
        let mut want = reference.screen().grid();
        got_final(
            &mut port,
            &mut want,
            &format!("{name} at {}x{} at rest", size.0, size.1),
        );
    }
    println!("compared so far: {}", COMPARED.load(Ordering::SeqCst));
}

/// The footer shows the level that is sent, also where the reference calls it unavailable, and
/// follows a level picked for the model in use, where the reference keeps the saved route's;
/// the pickers offer each provider's own levels.
fn on_purpose(want: &mut ubume_testkit::Grid, got: &mut ubume_testkit::Grid) {
    for (theirs, ours) in [
        ("(High unavail", "(High)"),
        ("GPT-5.1 Codex (Medium)", "GPT-5.1 Codex (High)"),
    ] {
        intended::footer_apart(&mut want.rows, &mut got.rows, theirs, ours);
    }
    intended::without_level_rows(want, got);
}

fn got_final(port: &mut PtySession, want: &mut ubume_testkit::Grid, label: &str) {
    let mut got = port.screen().grid();
    on_purpose(want, &mut got);
    got.assert_looks_like(want, label);
    COMPARED.fetch_add(1, Ordering::SeqCst);
}

fn joined(parts: &[Vec<&'static str>]) -> Vec<&'static str> {
    parts.iter().flatten().copied().collect()
}

#[test]
fn the_provider_picker_looks_the_same_as_it_moves_and_closes() {
    run(
        "the provider picker",
        &Setup::claude(),
        &joined(&[command("/providers"), vec![DOWN, DOWN, DOWN, ESC]]),
    );
}

#[test]
fn the_local_backend_list_looks_the_same() {
    run(
        "the local backend list",
        &Setup::claude(),
        &joined(&[
            command("/providers"),
            vec![DOWN, DOWN, DOWN, DOWN, DOWN, ENTER, DOWN, ESC],
        ]),
    );
}

/// Escape takes the focus away in Ink; the application gives it back to the open screen.
#[test]
fn the_keys_after_an_escape_reach_what_is_open() {
    run(
        "keys after leaving the local list",
        &Setup::claude(),
        &joined(&[
            command("/providers"),
            vec![DOWN, DOWN, DOWN, DOWN, DOWN, ENTER, ESC, "k", "j", ESC, "h"],
        ]),
    );
    run(
        "typing after an escape on the main screen",
        &Setup::claude(),
        &["h", ESC, "i", "\t", "j", "\x1b[Z", "k"],
    );
}

#[test]
fn the_model_picker_opened_from_the_provider_list_looks_the_same() {
    run(
        "the model picker from the providers",
        &Setup::claude(),
        &joined(&[command("/providers"), vec![DOWN, "m", DOWN, DOWN, ESC]]),
    );
}

#[test]
fn the_claude_model_picker_looks_the_same() {
    run(
        "the claude model picker",
        &Setup::claude(),
        &joined(&[command("/models"), vec![DOWN, DOWN, ESC]]),
    );
}

#[test]
fn the_codex_model_picker_looks_the_same_with_its_effort_slider() {
    run(
        "the codex model picker",
        &Setup::codex(),
        &joined(&[
            command("/models"),
            vec![DOWN, RIGHT, RIGHT, LEFT, DOWN, ESC],
        ]),
    );
}

#[test]
fn the_reasoning_picker_looks_the_same_and_choosing_a_level_leaves_the_same_notice() {
    run(
        "the reasoning picker",
        &Setup::codex(),
        &joined(&[command("/reasoning"), vec![DOWN, ENTER]]),
    );
    run(
        "the reasoning picker closed",
        &Setup::codex(),
        &joined(&[command("/reasoning"), vec![DOWN, DOWN, ESC]]),
    );
}

#[test]
fn the_auth_panel_looks_the_same_as_the_preference_changes() {
    run(
        "the auth panel",
        &Setup::claude(),
        &joined(&[command("/auth"), vec!["2", "3", "1", "x", "q"]]),
    );
    run(
        "the auth panel refreshed",
        &Setup::claude(),
        &joined(&[command("/auth"), vec!["r", ESC]]),
    );
}
