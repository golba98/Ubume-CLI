//! The program itself in a pseudo-terminal: it starts, draws, follows the terminal's size and
//! gives the terminal back however it ends.
#![cfg(unix)]

use std::process::Command;
use std::time::Duration;

use ubume_testkit::{IsolatedEnv, PtySession};

const BIN: &str = env!("CARGO_BIN_EXE_ubume");

fn start(env: &IsolatedEnv, columns: u16, rows: u16) -> PtySession {
    let project = env.project();
    let program = std::path::Path::new(BIN);
    let mut session =
        PtySession::spawn_in(program, &[], &env.vars(), Some(&project), columns, rows);
    session.wait_for("the header", Duration::from_secs(20), |screen| {
        screen.viewport().iter().any(|row| row.contains("v0.1.18"))
    });
    session.settle(Duration::from_millis(400));
    session
}

fn signal(session: &PtySession, name: &str) {
    let pid = session.process_id().to_string();
    let sent = Command::new("/bin/kill").args([name, &pid]).status();
    assert!(sent.expect("kill runs").success());
}

#[test]
fn it_takes_the_terminal_and_gives_it_back_when_told_to_end() {
    for (name, code) in [("-TERM", 0), ("-INT", 0), ("-HUP", 129)] {
        let env = IsolatedEnv::new();
        let mut session = start(&env, 100, 30);
        let screen = session.screen();
        assert!(
            screen.bracketed_paste() && screen.cursor_hidden() && !screen.alternate_screen(),
            "{}",
            screen.describe()
        );
        signal(&session, name);
        assert_eq!(session.wait_exit(Duration::from_secs(10)), code, "{name}");
        let screen = session.screen();
        assert!(
            !screen.bracketed_paste() && !screen.cursor_hidden(),
            "{name}: {}",
            screen.describe()
        );
        assert!(screen.viewport().iter().any(|row| row.contains("v0.1.18")));
    }
}

#[test]
fn it_follows_the_size_of_the_terminal() {
    let env = IsolatedEnv::new();
    let mut session = start(&env, 100, 30);
    for (columns, rows) in [(70, 30), (120, 40), (44, 20)] {
        session.resize(columns, rows);
        session.settle(Duration::from_millis(600));
        let screen = session.screen();
        let described = screen.describe();
        let headers = screen
            .viewport()
            .iter()
            .filter(|row| row.contains("v0.1.18"))
            .count();
        assert_eq!(headers, 1, "{columns}x{rows}: {described}");
    }
    signal(&session, "-TERM");
    assert_eq!(session.wait_exit(Duration::from_secs(10)), 0);
}
