//! Replays `golden/cli/interactive.json`: the reference's `startApp` run against stand-in
//! streams, up to the moment it hands the application to the renderer.
#![cfg_attr(windows, allow(dead_code, unused_imports, unused_variables))]

use serde::Deserialize;
use ubume_cli::interactive::{Preflight, REFUSED_EXIT_CODE, preflight};
use ubume_cli::launcher::Terminals;
use ubume_core::Platform;
use ubume_core::env::Env;
use ubume_json::{Object, Value};
use ubume_testkit::{Report, load_golden};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Case {
    #[serde(rename = "stdinIsTTY")]
    stdin_is_tty: bool,
    #[serde(rename = "stdoutIsTTY")]
    stdout_is_tty: bool,
    #[serde(rename = "stderrIsTTY")]
    stderr_is_tty: bool,
    platform: String,
    env: Object,
    argv: Vec<String>,
    settings: Option<String>,
    workspace: String,
    result: RunResult,
    thrown: Option<String>,
    stderr: String,
    stdout: String,
    cleanup: String,
    renders: Vec<Render>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RunResult {
    started: bool,
    exit_code: u8,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Render {
    launch_args: Value,
    #[serde(rename = "exitOnCtrlC")]
    exit_on_ctrl_c: bool,
    kitty_keyboard: Value,
    own_stdin: bool,
}

#[derive(Deserialize)]
struct Golden {
    cases: Vec<Case>,
}

fn golden() -> Golden {
    load_golden("cli", "interactive.json")
}

fn platform(name: &str) -> Platform {
    match name {
        "win32" => Platform::Win32,
        "linux" => Platform::Linux,
        "darwin" => Platform::Darwin,
        other => panic!("unknown platform {other}"),
    }
}

fn case_env(case: &Case) -> Env {
    Env::from_pairs(
        platform(&case.platform),
        case.env
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str().expect("text"))),
    )
}

fn describe(case: &Case) -> String {
    format!(
        "{} tty={}{}{} env={} argv={:?}",
        case.platform,
        u8::from(case.stdin_is_tty),
        u8::from(case.stdout_is_tty),
        u8::from(case.stderr_is_tty),
        ubume_json::stringify(&Value::Object(case.env.clone())),
        case.argv,
    )
}

#[test]
fn starting_the_interface_is_decided_as_the_reference_decides_it() {
    let golden = golden();
    let mut report = Report::default();
    for case in &golden.cases {
        assert_eq!(case.thrown, None, "the reference never throws here");
        let terminals = Terminals {
            stdin: case.stdin_is_tty,
            stdout: case.stdout_is_tty,
            stderr: case.stderr_is_tty,
        };
        let got = preflight(
            &case.argv,
            &case_env(case),
            platform(&case.platform),
            terminals,
        );
        let (started, stderr) = match &got {
            Preflight::Refuse { stderr } => (false, stderr.clone()),
            Preflight::Proceed(checked) => (true, checked.stderr.clone()),
        };
        report.check(
            || format!("started: {}", describe(case)),
            &started,
            &case.result.started,
        );
        report.check(
            || format!("standard error: {}", describe(case)),
            &stderr,
            &case.stderr,
        );
        let exit_code = if started { 0 } else { REFUSED_EXIT_CODE };
        report.check(
            || format!("exit code: {}", describe(case)),
            &exit_code,
            &case.result.exit_code,
        );
        report.check(
            || format!("handed to the renderer: {}", describe(case)),
            &usize::from(started),
            &case.renders.len(),
        );
        if let (Preflight::Proceed(checked), Some(render)) = (&got, case.renders.first()) {
            report.check(
                || format!("launch arguments: {}", describe(case)),
                &ubume_json::to_value(&checked.launch_args).expect("launch arguments as JSON"),
                &render.launch_args,
            );
            report.check(
                || format!("kitty keyboard: {}", describe(case)),
                &checked.kitty_keyboard,
                &!render.kitty_keyboard.is_null(),
            );
            // The application owns Ctrl+C, and without a real terminal on standard input the
            // reference installs no query reader of its own.
            assert!(!render.exit_on_ctrl_c);
            assert!(!render.own_stdin);
        } else {
            // A refused start writes nothing to the terminal, before or after.
            assert_eq!(case.stdout, "", "{}", describe(case));
            assert_eq!(case.cleanup, "", "{}", describe(case));
        }
    }
    report.finish("starting the interface");
}

/// The window title, from the settings file and the workspace folder on disk.
#[cfg(unix)]
#[test]
fn the_window_title_at_startup_matches_the_reference() {
    use ubume_cli::interactive::startup_title;
    use ubume_core::Host;
    use ubume_core::config::persistence::SettingsStore;
    use ubume_core::terminal::terminal_title::build_terminal_title_sequence;

    let golden = golden();
    let root = tempfile::tempdir().unwrap();
    let root = root.path().canonicalize().unwrap();
    let home = root.join("home");
    std::fs::create_dir_all(&home).unwrap();
    let settings_path = home.join(".ubume-settings.json");
    let mut report = Report::default();
    for case in golden.cases.iter().filter(|case| case.result.started) {
        let workspace = case.workspace.replace("<root>", &root.to_string_lossy());
        std::fs::create_dir_all(&workspace).unwrap();
        let _ = std::fs::remove_file(&settings_path);
        if let Some(settings) = &case.settings {
            std::fs::write(&settings_path, settings).unwrap();
        }
        let home_text = home.to_string_lossy().into_owned();
        let env = Env::from_pairs(
            Platform::Darwin,
            [
                ("HOME", home_text.as_str()),
                ("USERPROFILE", home_text.as_str()),
                ("CODEX_WORKSPACE_ROOT", workspace.as_str()),
            ],
        );
        let host = Host::new(Platform::Darwin, env, &home_text, &root.to_string_lossy());
        let settings = SettingsStore::new().load_settings(&host);
        let sequence = build_terminal_title_sequence(&startup_title(&host, &settings));
        // The title is the first thing written; the terminal modes follow it.
        let written = case
            .stdout
            .rsplit_once('\u{7}')
            .map_or("", |(title, _)| title);
        report.check(
            || {
                format!(
                    "title: workspace {:?}, settings {:?}",
                    case.workspace, case.settings
                )
            },
            &sequence.trim_end_matches('\u{7}').to_string(),
            &written.to_string(),
        );
        // Then mouse reporting is turned off and bracketed paste on, and both are undone
        // when the interface ends.
        assert!(case.stdout.contains("\u{1b}[?1000l"));
        assert!(case.stdout.contains("\u{1b}[?2004h"));
        assert!(case.cleanup.contains("\u{1b}[?2004l"));
    }
    report.finish("the window title at startup");
}
