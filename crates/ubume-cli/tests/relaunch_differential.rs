//! Moving to another folder with `/workspace relaunch`, side by side with the reference: a
//! second session takes over the terminal, works there, and ends the whole program when it
//! ends.
//!
//! Needs the reference checkout and its runtime, so it runs only when `UBUME_TS_ORACLE` names
//! it (see `differential.rs`).

use std::path::{Path, PathBuf};
use std::time::Duration;

use ubume_testkit::{Grid, IsolatedEnv, PtySession};

fn start(oracle: Option<&Path>, env: &IsolatedEnv, args: &[&str]) -> PtySession {
    let launcher = oracle.map(|oracle| oracle.join("bin/ubume.js").display().to_string());
    let program = match oracle {
        Some(_) => env.root().join("bin").join("node"),
        None => PathBuf::from(env!("CARGO_BIN_EXE_ubume")),
    };
    let args: Vec<&str> = launcher
        .iter()
        .map(String::as_str)
        .chain(args.iter().copied())
        .collect();
    PtySession::spawn_in(&program, &args, &env.vars(), Some(&env.project()), 100, 30)
}

fn submit(session: &mut PtySession, text: &str) {
    session.send(text.as_bytes());
    session.settle(Duration::from_millis(400));
    session.send(b"\r");
}

fn shows(session: &mut PtySession, what: &str) {
    session.wait_for(what, Duration::from_secs(30), |screen| {
        screen.viewport().iter().any(|row| row.contains(what))
    });
    session.settle(Duration::from_millis(2500));
}

/// The screen, with the sandbox's random name, which differs between the two, written as `x`.
fn picture(session: &mut PtySession, env: &IsolatedEnv) -> Grid {
    let root = env.root().display().to_string();
    let name: Vec<String> = root
        .rsplit('/')
        .next()
        .expect("a name")
        .chars()
        .map(String::from)
        .collect();
    let mut grid = session.screen().grid();
    for row in &mut grid.rows {
        for at in 0..row.len().saturating_sub(name.len()) {
            let cells = &mut row[at..at + name.len()];
            if cells.iter().zip(&name).all(|(cell, ch)| cell.text == *ch) {
                for cell in cells {
                    cell.text = "x".to_string();
                }
            }
        }
    }
    grid
}

/// The screens of one program, and its exit code.
fn visit(oracle: Option<&Path>) -> (Vec<(&'static str, Grid)>, u32) {
    let env = IsolatedEnv::new();
    env.pick_high_level();
    std::fs::create_dir(env.root().join("elsewhere")).expect("another folder");
    let mut session = start(oracle, &env, &["--no-clear"]);
    let mut screens = Vec::new();
    shows(&mut session, "Workspace: project");

    submit(&mut session, "/workspace relaunch ../nowhere");
    session.settle(Duration::from_millis(1500));
    screens.push(("a folder that does not exist", picture(&mut session, &env)));

    submit(&mut session, "/workspace relaunch ../elsewhere");
    shows(&mut session, "Workspace: elsewhere");
    screens.push(("the second session", picture(&mut session, &env)));

    session.send(b"typed in the second session");
    session.settle(Duration::from_millis(1000));
    screens.push(("typing there", picture(&mut session, &env)));

    // The draft goes first, then the session asks, then it ends.
    for _ in 0..3 {
        session.send(b"\x03");
        session.settle(Duration::from_millis(300));
    }
    let code = session.wait_exit(Duration::from_secs(20));
    screens.push(("after the end", picture(&mut session, &env)));
    (screens, code)
}

/// What one program whose second session cannot start shows afterwards.
struct InVain {
    screens: Vec<(&'static str, Grid)>,
    /// What it wrote from Enter until it gave the reason.
    leaving: String,
    reason: String,
    code: u32,
}

/// Moves to a folder after `prevent` has made that impossible.
fn visit_in_vain(mut session: PtySession, env: &IsolatedEnv, prevent: impl FnOnce()) -> InVain {
    let mut screens = Vec::new();
    shows(&mut session, "Workspace: project");
    prevent();
    session.send(b"/workspace relaunch ../elsewhere");
    session.settle(Duration::from_millis(400));
    session.take_output();
    session.send(b"\r");
    // The first session draws a new screen; what went wrong is above it.
    session.wait_for("the reason", Duration::from_secs(30), |screen| {
        let above = screen.scrollback_rows().join("\n");
        let shown = screen.viewport().join("\n");
        above.contains("Workspace relaunch failed")
            && shown.contains("Workspace: project")
            && shown.contains("Ask Ubume")
    });
    session.settle(Duration::from_millis(2500));
    let written = String::from_utf8_lossy(&session.take_output()).into_owned();
    let (leaving, rest) = written
        .split_once("Workspace relaunch failed")
        .expect("the reason");
    let reason = rest.lines().next().expect("a line").to_string();
    screens.push(("back in the first session", picture(&mut session, env)));

    session.send(b"still here");
    session.settle(Duration::from_millis(1000));
    screens.push(("typing there", picture(&mut session, env)));
    for _ in 0..3 {
        session.send(b"\x03");
        session.settle(Duration::from_millis(300));
    }
    let code = session.wait_exit(Duration::from_secs(20));
    screens.push(("after the end", picture(&mut session, env)));
    InVain {
        screens,
        leaving: leaving.to_string(),
        reason,
        code,
    }
}

#[cfg(unix)]
#[test]
fn a_move_that_cannot_start_comes_back_to_the_first_session() {
    use std::os::unix::fs::PermissionsExt;

    let Some(oracle) = ubume_testkit::oracle_dir() else {
        return;
    };
    let visit = |oracle: Option<&Path>| {
        let env = IsolatedEnv::new();
        env.pick_high_level();
        let elsewhere = env.root().join("elsewhere");
        std::fs::create_dir(&elsewhere).expect("another folder");
        let mode = |mode| {
            std::fs::set_permissions(&elsewhere, std::fs::Permissions::from_mode(mode))
                .expect("permissions");
        };
        let session = start(oracle, &env, &["--no-clear"]);
        let seen = visit_in_vain(session, &env, || mode(0o000));
        mode(0o700);
        seen
    };
    let want = visit(Some(&oracle));
    let got = visit(None);
    for ((name, want), (_, got)) in want.screens.iter().zip(&got.screens) {
        got.assert_looks_like(want, name);
    }
    // Each names its own program.
    let cause = |reason: &str| reason.split('\'').next().map(str::to_string);
    assert_eq!(cause(&got.reason), cause(&want.reason));
    // Neither draws the application again before it leaves.
    for side in [&want, &got] {
        assert!(!side.leaving.contains('╭'), "{:?}", side.leaving);
    }
    assert_eq!(got.code, want.code);
}

/// The application is replaced while it runs: it stays usable, and says what went wrong.
#[test]
fn a_program_that_is_gone_leaves_the_session_usable() {
    let env = IsolatedEnv::new();
    env.pick_high_level();
    std::fs::create_dir(env.root().join("elsewhere")).expect("another folder");
    let program = env.root().join("program");
    std::fs::copy(env!("CARGO_BIN_EXE_ubume"), &program).expect("a copy of the program");
    let vars = env.vars();
    let session = PtySession::spawn_in(
        &program,
        &["--no-clear"],
        &vars,
        Some(&env.project()),
        100,
        30,
    );
    let seen = visit_in_vain(session, &env, || {
        std::fs::remove_file(&program).expect("the program goes away");
    });
    assert!(
        seen.reason
            .starts_with(": Error: ENOENT: no such file or directory, posix_spawn"),
        "{}",
        seen.reason
    );
    assert!(!seen.leaving.contains('╭'), "{:?}", seen.leaving);
    let text = |at: usize| seen.screens[at].1.text().join("\n");
    assert!(text(0).contains("Workspace: project"), "{}", text(0));
    assert!(text(1).contains("still here"), "{}", text(1));
    assert_eq!(seen.code, 0);
}

#[test]
fn a_move_to_another_folder_looks_the_same_and_ends_the_same() {
    let Some(oracle) = ubume_testkit::oracle_dir() else {
        return;
    };
    let (want, want_code) = visit(Some(&oracle));
    let (got, got_code) = visit(None);
    for ((name, want), (_, got)) in want.iter().zip(&got) {
        println!("{name}");
        for (want, got) in want.text().iter().zip(got.text()) {
            println!("{want:<100}|{got}");
        }
        got.assert_looks_like(want, name);
    }
    assert_eq!(got_code, want_code);
}
