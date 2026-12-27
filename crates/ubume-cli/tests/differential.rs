//! Side by side: the reference application and this one, each in its own pseudo-terminal and
//! its own throwaway home, driven through the same steps and compared where they come to rest.
//!
//! These tests need the reference checkout and its runtime, so they run only when
//! `UBUME_TS_ORACLE` names it:
//!
//! ```text
//! UBUME_TS_ORACLE=/path/to/ubume-ts-oracle cargo test --locked -p ubume-cli --test differential
//! ```
//!
//! Neither application can reach a provider or the network from its sandbox: provider
//! commands do not resolve, proxies refuse connections and the update check is off.

use std::time::Duration;

use ubume_core::workspace::app_data::workspace_storage_key;
use ubume_testkit::{IsolatedEnv, PtySession};

/// The reference application, started through its own launcher in `env`.
fn reference(
    oracle: &std::path::Path,
    env: &IsolatedEnv,
    args: &[&str],
    columns: u16,
    rows: u16,
) -> PtySession {
    let node = env.root().join("bin").join("node");
    assert!(node.exists(), "node is needed to run the reference");
    let launcher = oracle.join("bin/ubume.js").display().to_string();
    let mut argv = vec![launcher.as_str()];
    argv.extend(args);
    PtySession::spawn_in(
        &node,
        &argv,
        &env.vars(),
        Some(&env.project()),
        columns,
        rows,
    )
}

/// Types `text` and then presses Enter. Keys arrive one write at a time, as from a keyboard:
/// text that arrives together with a line break is taken for a paste.
fn submit(session: &mut PtySession, text: &str) {
    session.send(text.as_bytes());
    session.settle(Duration::from_millis(300));
    session.send(b"\r");
}

/// The harness itself: the reference runs in its sandbox, draws its first screen without
/// reaching a provider, and leaves cleanly when told to.
#[test]
fn the_reference_starts_in_its_sandbox_and_leaves_cleanly() {
    let Some(oracle) = ubume_testkit::oracle_dir() else {
        return;
    };
    let env = IsolatedEnv::new();
    env.pick_high_level();
    let mut session = reference(&oracle, &env, &[], 100, 30);
    session.wait_for("the composer", Duration::from_secs(30), |screen| {
        screen
            .viewport()
            .iter()
            .any(|row| row.contains("Ask Ubume, run !shell, or use /command"))
    });
    session.settle(Duration::from_millis(1500));
    let screen = session.screen();
    let rows = screen.viewport();
    assert!(
        rows.iter().any(|row| row.ends_with("Ubume v0.1.18")),
        "{}",
        screen.describe()
    );
    assert!(
        rows.iter().any(|row| row.ends_with("Workspace: project")),
        "{}",
        screen.describe()
    );
    assert!(screen.bracketed_paste() && screen.cursor_hidden() && !screen.alternate_screen());

    submit(&mut session, "/exit");
    assert_eq!(session.wait_exit(Duration::from_secs(15)), 0);
    let screen = session.screen();
    assert!(
        !screen.bracketed_paste() && !screen.cursor_hidden() && !screen.alternate_screen(),
        "{}",
        screen.describe()
    );
}

/// The program of this repository, started in `env`.
fn port(env: &IsolatedEnv, args: &[&str], columns: u16, rows: u16) -> PtySession {
    PtySession::spawn_in(
        std::path::Path::new(env!("CARGO_BIN_EXE_ubume")),
        args,
        &env.vars(),
        Some(&env.project()),
        columns,
        rows,
    )
}

/// The first screen, side by side, at the sizes where its layout changes.
#[test]
fn the_first_screen_looks_the_same() {
    let Some(oracle) = ubume_testkit::oracle_dir() else {
        return;
    };
    for (columns, rows) in [(100, 30), (80, 24), (140, 45), (60, 20), (44, 16)] {
        let screens = [true, false].map(|of_reference| {
            let env = IsolatedEnv::new();
            env.pick_high_level();
            let mut session = if of_reference {
                reference(&oracle, &env, &[], columns, rows)
            } else {
                port(&env, &[], columns, rows)
            };
            session.wait_for("the header", Duration::from_secs(30), |screen| {
                screen.viewport().iter().any(|row| row.contains("v0.1.18"))
            });
            session.settle(Duration::from_millis(2500));
            session.screen().grid()
        });
        let [want, got] = &screens;
        println!("{columns}x{rows}");
        for (want, got) in want.text().iter().zip(got.text()) {
            println!("{want:<width$}|{got}", width = usize::from(columns));
        }
        got.assert_looks_like(want, &format!("the first screen at {columns}x{rows}"));
    }
}

/// Runs a program to its end in `env` and returns its exit code, output and errors, with the
/// sandbox's own folder written as `<root>` and the id made from it as `<workspace>`.
fn finished(
    mut command: std::process::Command,
    env: &IsolatedEnv,
) -> (Option<i32>, String, String) {
    let output = command
        .env_clear()
        .envs(env.vars())
        .current_dir(env.project())
        .stdin(std::process::Stdio::null())
        .output()
        .expect("the program runs");
    let root = env.root().display().to_string();
    let project = env.project().display().to_string();
    let workspace = workspace_storage_key(&project);
    let text = |bytes: &[u8]| {
        String::from_utf8_lossy(bytes)
            .replace(&root, "<root>")
            .replace(&workspace, "<workspace>")
    };
    (
        output.status.code(),
        text(&output.stdout),
        text(&output.stderr),
    )
}

/// The terminal commands, side by side, through each program's own entry.
#[test]
fn terminal_commands_print_the_same() {
    let Some(oracle) = ubume_testkit::oracle_dir() else {
        return;
    };
    let commands: [&[&str]; 14] = [
        &["--help"],
        &["status"],
        &["status", "--json"],
        &["config"],
        &["config", "--json"],
        &["providers"],
        &["providers", "--json"],
        &["models", "--provider", "anthropic"],
        &["sessions", "list"],
        &["sessions", "show"],
        &["sessions", "show", "chat_missing", "--json"],
        &["exec"],
        &["exec", "--json", "hello"],
        &["exec", "--provider", "nobody", "hello"],
    ];
    for args in commands {
        let [want, got] = [true, false].map(|of_reference| {
            let env = IsolatedEnv::new();
            env.pick_high_level();
            let mut command = if of_reference {
                let mut node = std::process::Command::new(env.root().join("bin").join("node"));
                node.arg(oracle.join("bin/ubume.js"));
                node
            } else {
                std::process::Command::new(env!("CARGO_BIN_EXE_ubume"))
            };
            command.args(args);
            finished(command, &env)
        });
        assert_eq!(got, want, "ubume {}", args.join(" "));
    }
}
