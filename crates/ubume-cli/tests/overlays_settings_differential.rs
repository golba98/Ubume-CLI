//! The settings screens side by side with the reference's: each scenario starts the reference
//! application and this one in their own pseudo-terminals and throwaway homes, types the same
//! keys, and compares the screens where they come to rest after every step.
//!
//! These tests need the reference checkout and its runtime, so they run only when
//! `UBUME_TS_ORACLE` names it (see `differential.rs`).

use std::path::Path;
use std::time::Duration;

use ubume_core::provider_launcher::workspace_config::get_provider_workspace_config_file;
use ubume_core::workspace::workspace_root::resolve_workspace_root;
use ubume_core::{Env, Host, Platform};
use ubume_testkit::{Grid, IsolatedEnv, PtySession};

const DOWN: &str = "\x1b[B";
const UP: &str = "\x1b[A";
const LEFT: &str = "\x1b[D";
const RIGHT: &str = "\x1b[C";
const END: &str = "\x1b[F";
const HOME: &str = "\x1b[H";
const ENTER: &str = "\r";
const ESC: &str = "\x1b";

const CODEXA: &str = r#"{"activeRoute":{"providerId":"codexa-native","modelId":"codexa-934m-base","backendKind":"codexa-native-pytorch","reasoning":"none"},"providers":{"codexa-native":{"codexaNative":{"generation":{"preset":"evaluation"}}}}}"#;
const CODEXA_INVALID: &str = r#"{"activeRoute":{"providerId":"codexa-native","modelId":"codexa-934m-base","backendKind":"codexa-native-pytorch","reasoning":"none"},"providers":{"codexa-native":{"codexaNative":{"generation":{"temperature":-1}}}}}"#;

/// One step: text typed (and Enter after it in a separate write when `submit`), or one key.
enum Act {
    Command(&'static str),
    Key(&'static str),
}

struct Scenario {
    name: &'static str,
    columns: u16,
    rows: u16,
    steps: Vec<Act>,
    /// Saved provider choices, when the scenario needs a route.
    providers: Option<&'static str>,
    env: &'static [(&'static str, &'static str)],
}

fn host_of(env: &IsolatedEnv, cwd: &Path) -> Host {
    let pairs = env
        .vars()
        .into_iter()
        .map(|(name, value)| (name.to_string(), value.to_string()));
    Host::new(
        Platform::current(),
        Env::from_pairs(Platform::current(), pairs),
        &env.home().display().to_string(),
        &cwd.display().to_string(),
    )
}

/// Starts one program in a home of its own, which must outlive it.
fn start(of_reference: bool, oracle: &Path, scenario: &Scenario) -> (PtySession, IsolatedEnv) {
    let mut env = IsolatedEnv::new();
    env.pick_high_level();
    // The workspace is `~/work`, so the preview's path reads alike in both homes.
    let work = env.home().join("work");
    std::fs::create_dir_all(&work).expect("work folder");
    env.set("UBUME_CHANNEL", "local-dev");
    for (name, value) in scenario.env {
        env.set(name, value);
    }
    if let Some(providers) = scenario.providers {
        let host = host_of(&env, &work);
        let file = get_provider_workspace_config_file(&host, &resolve_workspace_root(&host), false);
        std::fs::create_dir_all(Path::new(&file).parent().expect("a folder")).expect("folder");
        std::fs::write(&file, providers).expect("providers written");
    }
    let mut session = if of_reference {
        let node = env.root().join("bin").join("node");
        assert!(node.exists(), "node is needed to run the reference");
        let launcher = oracle.join("bin/ubume.js").display().to_string();
        PtySession::spawn_in(
            &node,
            &[launcher.as_str()],
            &env.vars(),
            Some(&work),
            scenario.columns,
            scenario.rows,
        )
    } else {
        PtySession::spawn_in(
            Path::new(env!("CARGO_BIN_EXE_ubume")),
            &[],
            &env.vars(),
            Some(&work),
            scenario.columns,
            scenario.rows,
        )
    };
    session.wait_for("the composer", Duration::from_secs(30), |screen| {
        screen.viewport().iter().any(|row| row.contains("v0.1.18"))
    });
    session.settle(Duration::from_millis(2500));
    (session, env)
}

/// Takes both programs through the steps and returns their screens after each: the
/// reference's, then the port's.
fn screens(oracle: &Path, scenario: &Scenario) -> Vec<(Grid, Grid)> {
    let (mut want, _want_env) = start(true, oracle, scenario);
    let (mut got, _got_env) = start(false, oracle, scenario);
    let mut seen = Vec::new();
    for step in &scenario.steps {
        let bytes = match step {
            Act::Command(text) => {
                for session in [&mut want, &mut got] {
                    session.send(text.as_bytes());
                    session.settle(Duration::from_millis(300));
                }
                want.settle_alike(&mut got, Duration::from_secs(10));
                ENTER
            }
            Act::Key(bytes) => *bytes,
        };
        // These may start an animation, whose frames can be far apart on a busy computer.
        let animates = matches!(step, Act::Key(key) if *key == ENTER || *key == "r");
        for session in [&mut want, &mut got] {
            session.send(bytes.as_bytes());
        }
        for session in [&mut want, &mut got] {
            session.settle(Duration::from_millis(if animates { 1500 } else { 400 }));
        }
        want.settle_alike(&mut got, Duration::from_secs(10));
        seen.push((want.screen().grid(), got.screen().grid()));
    }
    seen
}

/// Runs a scenario in both programs and returns how many screens were compared.
fn run(scenario: Scenario) -> usize {
    let Some(oracle) = ubume_testkit::oracle_dir() else {
        return 0;
    };
    let seen = screens(&oracle, &scenario);
    for (index, (want, got)) in seen.iter().enumerate() {
        let what = format!(
            "{} at {}x{}, after step {index}",
            scenario.name, scenario.columns, scenario.rows
        );
        println!("{what}");
        for (want, got) in want.text().iter().zip(got.text()) {
            println!(
                "{want:<width$}|{got}",
                width = usize::from(scenario.columns)
            );
        }
        got.assert_looks_like(want, &what);
    }
    seen.len()
}

fn at_sizes(
    name: &'static str,
    sizes: &[(u16, u16)],
    steps: impl Fn() -> Vec<Act>,
    providers: Option<&'static str>,
    env: &'static [(&'static str, &'static str)],
) {
    let mut compared = 0;
    for &(columns, rows) in sizes {
        compared += run(Scenario {
            name,
            columns,
            rows,
            steps: steps(),
            providers,
            env,
        });
    }
    println!("{name}: {compared} screens compared");
}

const SIZES: [(u16, u16); 2] = [(100, 30), (80, 24)];

#[test]
fn the_preferences_move_open_and_close_alike() {
    at_sizes(
        "preferences",
        &SIZES,
        || {
            vec![
                Act::Command("/preferences"),
                Act::Key(DOWN),
                Act::Key(DOWN),
                Act::Key(UP),
                Act::Key(END),
                Act::Key(HOME),
                Act::Key(ENTER),
                Act::Key(ESC),
                Act::Key(ESC),
            ]
        },
        None,
        &[],
    );
}

#[test]
fn the_preferences_open_their_pickers_and_come_back_alike() {
    at_sizes(
        "preference pickers",
        &SIZES,
        || {
            vec![
                Act::Command("/preferences"),
                Act::Key(DOWN),
                Act::Key(ENTER),
                Act::Key(DOWN),
                Act::Key(ENTER),
                Act::Key(DOWN),
                Act::Key(DOWN),
                Act::Key(ENTER),
                Act::Key(ESC),
                Act::Key(DOWN),
                Act::Key(ENTER),
                Act::Key(ESC),
                Act::Key(END),
                Act::Key(ENTER),
                Act::Key(DOWN),
                Act::Key(ENTER),
            ]
        },
        None,
        &[],
    );
}

#[test]
fn the_logo_rendering_picker_looks_and_works_alike() {
    at_sizes(
        "logo rendering",
        &[(100, 30), (80, 24), (60, 12)],
        || {
            vec![
                Act::Command("/preferences"),
                Act::Key(DOWN),
                Act::Key(DOWN),
                Act::Key(DOWN),
                Act::Key(ENTER),
                Act::Key(DOWN),
                Act::Key(DOWN),
                Act::Key("r"),
                Act::Key(ESC),
                Act::Key(UP),
                Act::Key(END),
                Act::Key(ENTER),
                Act::Key(ESC),
                Act::Key(ENTER),
                Act::Key(DOWN),
                Act::Key(ENTER),
                Act::Key(ENTER),
            ]
        },
        None,
        &[],
    );
}

#[test]
fn the_logo_rendering_replay_without_animation_looks_alike() {
    at_sizes(
        "logo rendering without animation",
        &[(100, 30), (60, 12)],
        || {
            vec![
                Act::Command("/preferences"),
                Act::Key(DOWN),
                Act::Key(DOWN),
                Act::Key(DOWN),
                Act::Key(ENTER),
                Act::Key("r"),
                Act::Key(ESC),
                Act::Key(END),
                Act::Key(ENTER),
            ]
        },
        None,
        &[("UBUME_NO_STARTUP_ANIMATION", "1")],
    );
}

#[test]
fn the_settings_cycle_save_and_discard_alike() {
    at_sizes(
        "settings",
        &SIZES,
        || {
            vec![
                Act::Command("/settings"),
                Act::Key(RIGHT),
                Act::Key(DOWN),
                Act::Key(LEFT),
                Act::Key(DOWN),
                Act::Key(RIGHT),
                Act::Key(UP),
                Act::Key(ENTER),
                Act::Command("/settings"),
                Act::Key(RIGHT),
                Act::Key(ESC),
                Act::Command("/settings"),
            ]
        },
        None,
        &[],
    );
}

#[test]
fn the_codexa_settings_save_alike() {
    at_sizes(
        "codexa settings",
        &SIZES,
        || {
            vec![
                Act::Command("/settings"),
                Act::Key(RIGHT),
                Act::Key(RIGHT),
                Act::Key(DOWN),
                Act::Key(RIGHT),
                Act::Key(ESC),
                Act::Command("/settings"),
                Act::Key(RIGHT),
                Act::Key(ENTER),
                Act::Command("/settings"),
            ]
        },
        Some(CODEXA),
        &[],
    );
}

#[test]
fn invalid_codexa_settings_look_alike() {
    at_sizes(
        "invalid codexa settings",
        &SIZES,
        || {
            vec![
                Act::Command("/settings"),
                Act::Key(DOWN),
                Act::Key(RIGHT),
                Act::Key(ENTER),
                Act::Key(ESC),
            ]
        },
        Some(CODEXA_INVALID),
        &[],
    );
}
