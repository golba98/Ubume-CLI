//! The work overlays side by side with the reference's: each scenario starts the reference
//! application and this one, each in its own pseudo-terminal and throwaway home with the same
//! files, types the same keys into both, and compares the two screens after every step.
//!
//! These tests need the reference checkout and its runtime, so they run only when
//! `UBUME_TS_ORACLE` names it (see `differential.rs`). The tool approval needs a provider
//! that asks, which two real programs cannot be given here; the screens tests cover it.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use ubume_testkit::{IsolatedEnv, LoopbackResponse, LoopbackServer, PtySession};

/// Screens compared by the scenarios of this process, printed at the end of each.
static COMPARED: AtomicUsize = AtomicUsize::new(0);

/// One step of a scenario.
#[derive(Clone, Copy)]
enum Step {
    /// Bytes written at once, as one read of the keyboard.
    Send(&'static str),
    /// A command or prompt: the text, a pause, and Enter in a write of its own.
    Say(&'static str),
    /// Lets this much time pass.
    Wait(u64),
    /// Compares the two screens.
    Compare(&'static str),
}

/// What a scenario starts both programs with.
struct Scenario {
    name: &'static str,
    steps: Vec<Step>,
    /// Files created under the sandbox root, as `(path, text)`.
    files: &'static [(&'static str, &'static str)],
    /// The body of a fake `npm`, if any.
    npm: Option<&'static str>,
    /// What the update check finds, if it is to find anything.
    latest: Option<&'static str>,
}

const NPM_OK: &str =
    "#!/bin/sh\nprintf 'added 1 package in 2s\\n'\nprintf 'ubume updated\\n'\nexit 0\n";

/// The sandbox of one size's two runs: both programs use the same folders, one after the
/// other, so that paths the screens show (the import's copies go under the data folder, named
/// after the workspace) are the same text in both. What the first run saved is removed
/// between the runs.
fn sandbox(scenario: &Scenario) -> IsolatedEnv {
    let env = IsolatedEnv::new();
    let root = env.root().display().to_string();
    for (path, text) in scenario.files {
        let file = format!("{root}/{path}");
        std::fs::create_dir_all(std::path::Path::new(&file).parent().expect("a parent"))
            .expect("folders");
        std::fs::write(&file, text).expect("a file");
    }
    if let Some(body) = scenario.npm {
        let file = format!("{root}/bin/npm");
        std::fs::write(&file, body).expect("npm");
        ubume_testkit::make_executable(&file);
    }
    env.pick_high_level();
    env
}

/// Forgets what an earlier run saved.
fn forget_saved(env: &IsolatedEnv) {
    for folder in ["data", "plans", "codex", "claude", "gemini", "vibe"] {
        let path = env.root().join(folder);
        let _ = std::fs::remove_dir_all(&path);
        if folder == "data" || folder == "plans" {
            std::fs::create_dir_all(&path).expect("folder");
        }
    }
    std::fs::write(
        env.home().join(".ubume-settings.json"),
        r#"{"updateCheck":{"enabled":false}}"#,
    )
    .expect("settings");
    env.pick_high_level();
}

fn start(
    of_reference: bool,
    oracle: &std::path::Path,
    env: &IsolatedEnv,
    tags: Option<&str>,
    size: (u16, u16),
) -> PtySession {
    let mut vars: Vec<(String, String)> = env
        .vars()
        .into_iter()
        .map(|(name, value)| (name.to_string(), value.to_string()))
        .collect();
    let mut set = |name: &str, value: &str| {
        vars.retain(|(have, _)| have != name);
        vars.push((name.to_string(), value.to_string()));
    };
    // Paths that name the sandbox would differ between the two programs.
    set("CODEX_EXECUTABLE", "/ubume-missing/codex");
    set("CLAUDE_EXECUTABLE", "/ubume-missing/claude");
    set("UBUME_USAGE_COOLDOWN_SECONDS", "0");
    if let Some(tags) = tags {
        set("UBUME_UPDATE_DIST_TAGS_URL", tags);
    }
    let pairs: Vec<(&str, &str)> = vars.iter().map(|(n, v)| (n.as_str(), v.as_str())).collect();
    let mut session = if of_reference {
        let node = env.root().join("bin").join("node");
        assert!(node.exists(), "node is needed to run the reference");
        let launcher = oracle.join("bin/ubume.js").display().to_string();
        PtySession::spawn_in(
            &node,
            &[launcher.as_str()],
            &pairs,
            Some(&env.project()),
            size.0,
            size.1,
        )
    } else {
        PtySession::spawn_in(
            std::path::Path::new(env!("CARGO_BIN_EXE_ubume")),
            &[],
            &pairs,
            Some(&env.project()),
            size.0,
            size.1,
        )
    };
    session.wait_for("the start-up screen", Duration::from_secs(30), |screen| {
        screen.viewport().iter().any(|row| row.contains("v0.1.18"))
    });
    session.settle(Duration::from_millis(2500));
    session
}

/// Types the steps into one program and returns the screen at each comparison.
fn record(session: &mut PtySession, steps: &[Step]) -> Vec<(&'static str, ubume_testkit::Grid)> {
    let mut screens = Vec::new();
    for step in steps {
        match *step {
            Step::Send(text) => {
                session.send(text.as_bytes());
                session.settle(Duration::from_millis(400));
            }
            Step::Say(text) => {
                session.send(text.as_bytes());
                session.settle(Duration::from_millis(300));
                session.send(b"\r");
                session.settle(Duration::from_millis(600));
            }
            Step::Wait(ms) => {
                std::thread::sleep(Duration::from_millis(ms));
                session.settle(Duration::from_millis(400));
            }
            Step::Compare(what) => screens.push((what, session.screen().grid())),
        }
    }
    screens
}

fn run(scenario: &Scenario) {
    let Some(oracle) = ubume_testkit::oracle_dir() else {
        return;
    };
    let server = scenario.latest.map(|latest| {
        let body = format!(r#"{{"latest":"{latest}"}}"#);
        LoopbackServer::start(move |_| LoopbackResponse::text(200, &body))
    });
    let tags = server
        .as_ref()
        .map(|server| format!("{}/dist-tags", server.url()));
    for size in [(100, 30), (80, 24)] {
        let env = sandbox(scenario);
        let [wanted, got] = [true, false].map(|of_reference| {
            forget_saved(&env);
            let mut session = start(of_reference, &oracle, &env, tags.as_deref(), size);
            let screens = record(&mut session, &scenario.steps);
            drop(session);
            screens
        });
        for ((what, want), (_, got)) in wanted.iter().zip(&got) {
            let label = format!("{}: {what} at {}x{}", scenario.name, size.0, size.1);
            println!("{label}");
            for (want, got) in want.text().iter().zip(got.text()) {
                println!("{want:<width$}|{got}", width = usize::from(size.0));
            }
            got.assert_looks_like(want, &label);
            COMPARED.fetch_add(1, Ordering::SeqCst);
        }
    }
    println!(
        "{}: {} screens compared so far",
        scenario.name,
        COMPARED.load(Ordering::SeqCst)
    );
}

const ESC: &str = "\x1b";
const DOWN: &str = "\x1b[B";
const RIGHT: &str = "\x1b[C";
const LEFT: &str = "\x1b[D";
const ENTER: &str = "\r";

#[test]
fn the_workbench_views_look_the_same() {
    run(&Scenario {
        name: "workbench",
        files: &[],
        npm: None,
        latest: None,
        steps: vec![
            Step::Say("/queue"),
            Step::Compare("queue"),
            Step::Send(ESC),
            Step::Compare("queue closed"),
            Step::Say("/transcript"),
            Step::Compare("transcript"),
            Step::Send(DOWN),
            Step::Send(ENTER),
            Step::Compare("transcript entry opened"),
            Step::Send("/"),
            Step::Send("ubume"),
            Step::Compare("transcript search"),
            Step::Send(ESC),
            Step::Compare("transcript search cleared"),
            Step::Send(ESC),
            Step::Say("/diff"),
            Step::Compare("diff"),
            Step::Send(RIGHT),
            Step::Compare("diff turn"),
            Step::Send(ESC),
            Step::Say("/rewind"),
            Step::Compare("rewind"),
            Step::Send(ESC),
            Step::Compare("back in the chat"),
        ],
    });
}

#[test]
fn the_usage_panel_looks_the_same() {
    run(&Scenario {
        name: "usage",
        files: &[],
        npm: None,
        latest: None,
        steps: vec![
            Step::Say("/usage"),
            Step::Wait(1500),
            Step::Compare("usage"),
            Step::Send(DOWN),
            Step::Send("\x1b[6~"),
            Step::Compare("scrolled"),
            Step::Send("r"),
            Step::Wait(1500),
            Step::Compare("refreshed"),
            Step::Send("q"),
            Step::Compare("closed"),
        ],
    });
}

#[test]
fn the_import_question_looks_the_same() {
    run(&Scenario {
        name: "import",
        files: &[("home/outside/notes.txt", "outside notes\n")],
        npm: None,
        latest: None,
        steps: vec![
            Step::Say("read ../home/outside/notes.txt carefully"),
            Step::Compare("question"),
            Step::Send(RIGHT),
            Step::Compare("cancel highlighted"),
            Step::Send(LEFT),
            Step::Send("\t"),
            Step::Compare("tab"),
            Step::Send(ENTER),
            Step::Wait(500),
            Step::Compare("cancelled"),
            Step::Say("read ../home/outside/notes.txt again"),
            Step::Send(ESC),
            Step::Wait(500),
            Step::Compare("escaped"),
        ],
    });
}

#[test]
fn the_update_prompt_looks_the_same() {
    run(&Scenario {
        name: "update",
        files: &[],
        npm: Some(NPM_OK),
        latest: Some("0.2.0"),
        steps: vec![
            Step::Say("/update"),
            Step::Wait(800),
            Step::Compare("question"),
            Step::Send(RIGHT),
            Step::Compare("later"),
            Step::Send(LEFT),
            Step::Send(ENTER),
            Step::Wait(2500),
            Step::Compare("installed"),
            Step::Send(ESC),
            Step::Compare("stayed"),
        ],
    });
}

#[test]
fn the_update_prompt_that_finds_nothing_looks_the_same() {
    run(&Scenario {
        name: "up to date",
        files: &[],
        npm: None,
        latest: Some("0.1.18"),
        steps: vec![
            Step::Say("/update"),
            Step::Wait(800),
            Step::Compare("up to date"),
            Step::Send(ENTER),
            Step::Compare("closed"),
        ],
    });
}
