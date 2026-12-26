//! Replays `parity/cli/launcher.ts`: the reference launcher run under Node with a fake Bun
//! that records how it was started, plus three helpers lifted from its source.
#![cfg_attr(windows, allow(dead_code, unused_imports, unused_variables))]

use std::fs;

use serde::Deserialize;
use ubume_cli::launcher::{
    Entry, MouseReportFilter, Outcome, Terminals, apply_environment, debug_launch_line, has_flag,
    normalize_terminal_title, plan,
};
use ubume_core::env::Env;
use ubume_core::{Host, Platform};
use ubume_json::{Object, Value};
use ubume_testkit::{Report, load_golden};

#[derive(Deserialize)]
struct Child {
    argv: Vec<String>,
    cwd: String,
    env: Object,
}

#[derive(Deserialize)]
struct Run {
    args: Vec<String>,
    env: Object,
    tty: bool,
    code: i32,
    stdout: String,
    stderr: String,
    child: Option<Child>,
}

#[derive(Deserialize)]
struct Title {
    title: String,
    normalized: String,
}

#[derive(Deserialize)]
struct Flags {
    args: Vec<String>,
    help: bool,
    version: bool,
}

#[derive(Deserialize)]
struct Mouse {
    chunks: Vec<String>,
    outputs: Vec<Option<String>>,
    cleared: Vec<Option<String>>,
}

#[derive(Deserialize)]
struct Golden {
    runs: Vec<Run>,
    titles: Vec<Title>,
    flags: Vec<Flags>,
    mouse: Vec<Mouse>,
}

fn golden() -> Golden {
    load_golden("cli", "launcher.json")
}

/// The folders the parity script ran in, rebuilt here.
struct Tree {
    _dir: tempfile::TempDir,
    root: String,
}

impl Tree {
    fn new() -> Tree {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let root = dir.path().canonicalize().expect("the directory resolves");
        let project = root.join("proj");
        fs::create_dir_all(project.join("sub")).unwrap();
        fs::create_dir(project.join("with space")).unwrap();
        fs::write(project.join("file.txt"), "x").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&project, root.join("link")).unwrap();
        Tree {
            root: root.to_string_lossy().into_owned(),
            _dir: dir,
        }
    }

    fn real(&self, text: &str) -> String {
        text.replace("<ROOT>", &self.root)
    }
}

const EXECUTABLE: &str = "/opt/ubume/bin/ubume";
const PACKAGE_ROOT: &str = "/opt/ubume";

#[cfg(unix)]
#[test]
fn launches_are_planned_as_the_reference_launcher_plans_them() {
    let golden = golden();
    let tree = Tree::new();
    let mut report = Report::default();
    let (mut exits, mut launches) = (0, 0);
    for run in &golden.runs {
        let args: Vec<String> = run.args.iter().map(|arg| tree.real(arg)).collect();
        let mut env = Env::from_pairs(Platform::current(), [("TERM", "xterm-256color")]);
        for (name, value) in &run.env {
            env.set(name, value.as_str().expect("text"));
        }
        let cwd = format!("{}/proj", tree.root);
        let host = Host::new(Platform::current(), env, &tree.root, &cwd);
        let terminals = Terminals {
            stdin: run.tty,
            stdout: run.tty,
            stderr: run.tty,
        };
        let what = |part: &str| format!("{part} of {:?} {:?} tty={}", run.args, run.env, run.tty);
        let outcome = plan(&args, &host, terminals);

        let Some(child) = &run.child else {
            exits += 1;
            let Outcome::Exit {
                code,
                stdout,
                stderr,
            } = outcome
            else {
                report.check(
                    || what("outcome"),
                    format!("{outcome:?}"),
                    "an exit".to_string(),
                );
                continue;
            };
            report.check(|| what("exit code"), i32::from(code), run.code);
            if run.tty {
                // A terminal carries both streams and ends lines with CR LF.
                report.check(
                    || what("terminal output"),
                    format!("{stdout}{stderr}"),
                    tree.real(&run.stdout).replace("\r\n", "\n"),
                );
            } else {
                report.check(|| what("stdout"), stdout, tree.real(&run.stdout));
                report.check(|| what("stderr"), stderr, tree.real(&run.stderr));
            }
            continue;
        };

        launches += 1;
        let Outcome::Launch(launch) = outcome else {
            report.check(
                || what("outcome"),
                format!("{outcome:?}"),
                "a launch".to_string(),
            );
            continue;
        };
        // The script starts `bun run --silent <entry> [-- <arguments>]`.
        let entry = if child.argv[2].ends_with("/src/cli.ts") {
            Entry::Headless
        } else {
            Entry::Interactive
        };
        let forwarded: Vec<String> = child
            .argv
            .iter()
            .skip(4)
            .map(|arg| tree.real(arg))
            .collect();
        report.check(|| what("entry"), launch.entry, entry);
        report.check(|| what("arguments"), launch.args.clone(), forwarded.clone());
        report.check(
            || what("workspace"),
            launch.workspace_root.clone(),
            tree.real(&child.cwd),
        );
        report.check(
            || what("timing"),
            launch.exec_timing,
            run.stderr
                .contains("[ubume exec timing] phase=launcher_start"),
        );

        let mut env = host.env.clone();
        apply_environment(
            &mut env,
            &launch,
            terminals,
            EXECUTABLE,
            PACKAGE_ROOT,
            1234.0,
        );
        for name in [
            "CODEX_WORKSPACE_ROOT",
            "UBUME_LAUNCH_KIND",
            "UBUME_PARENT_HAS_TTY",
            "UBUME_HEADLESS_BENCHMARK",
            "UBUME_INITIAL_TERMINAL_TITLE",
        ] {
            report.check(
                || what(name),
                env.get(name).map(str::to_string),
                child
                    .env
                    .get(name)
                    .and_then(Value::as_str)
                    .map(|value| tree.real(value)),
            );
        }
        // The script relaunches through Node, so its list starts with the script itself; the
        // port relaunches its own executable with the arguments alone. DIVERGENCES.md #2.
        let relaunch: Vec<String> =
            ubume_json::from_str(child.env["UBUME_RELAUNCH_ARGS"].as_str().expect("text"))
                .expect("a JSON list");
        report.check(
            || what("relaunch script"),
            relaunch[0].clone(),
            "<PACKAGE>/bin/ubume.js".to_string(),
        );
        report.check(
            || what("relaunch arguments"),
            env.get("UBUME_RELAUNCH_ARGS").map(str::to_string),
            Some(ubume_json::stringify(&Value::from(
                relaunch[1..]
                    .iter()
                    .map(|arg| tree.real(arg))
                    .collect::<Vec<_>>(),
            ))),
        );
        assert_eq!(env.get("UBUME_RELAUNCH_EXECUTABLE"), Some(EXECUTABLE));
        assert_eq!(env.get("UBUME_LAUNCHER_SCRIPT"), Some(EXECUTABLE));
        assert_eq!(env.get("UBUME_PACKAGE_ROOT"), Some(PACKAGE_ROOT));
        assert_eq!(env.get("UBUME_EXEC_TIMING_EPOCH_MS"), Some("1234"));

        // The debug line is the script's up to the argument list, which names Node there.
        let argv = vec![EXECUTABLE.to_string()];
        let line = debug_launch_line(&launch, &host.env, terminals, &argv);
        let wanted = run
            .stderr
            .lines()
            .find(|line| line.starts_with("[ubume:launch] "))
            .map(|line| line.split(" argv=").next().unwrap_or(line).to_string());
        report.check(
            || what("debug line"),
            line.map(|line| line.split(" argv=").next().unwrap_or(&line).to_string()),
            wanted,
        );
    }
    assert!(
        exits > 30 && launches > 60,
        "{exits} exits and {launches} launches"
    );
    report.finish("launcher runs");
}

#[test]
fn titles_flags_and_mouse_reports_match_the_reference_helpers() {
    let golden = golden();
    let mut report = Report::default();
    for case in &golden.titles {
        report.check(
            || format!("title {:?}", case.title),
            normalize_terminal_title(&case.title),
            case.normalized.clone(),
        );
    }
    for case in &golden.flags {
        report.check(
            || format!("--help in {:?}", case.args),
            has_flag(&case.args, "--help", "-h"),
            case.help,
        );
        report.check(
            || format!("--version in {:?}", case.args),
            has_flag(&case.args, "--version", "-v"),
            case.version,
        );
    }
    let mut resent = 0;
    for case in &golden.mouse {
        let mut filter = MouseReportFilter::default();
        let passed: Vec<Option<String>> =
            case.chunks.iter().map(|chunk| filter.feed(chunk)).collect();
        // DIVERGENCES.md: the script never empties its buffer, so it passes everything on
        // again with each chunk. Until something has been passed on the two agree.
        report.check(
            || format!("mouse filter over {:?}", case.chunks),
            passed.clone(),
            case.cleared.clone(),
        );
        let first_passed = case.outputs.iter().position(Option::is_some).unwrap_or(0);
        report.check(
            || format!("first answer over {:?}", case.chunks),
            passed[..=first_passed].to_vec(),
            case.outputs[..=first_passed].to_vec(),
        );
        if case.outputs != case.cleared {
            resent += 1;
        }
    }
    assert!(
        resent > 100,
        "the corpus shows the script passing input on twice"
    );
    report.finish("launcher helpers");
}

#[test]
fn titles_lose_escape_characters_and_text_reordering_marks() {
    use ubume_cli::launcher::normalize_terminal_title;
    assert_eq!(
        normalize_terminal_title("\u{1b}[31mred\u{1b}[0m"),
        "[31mred[0m"
    );
    // C1 controls become spaces, as the C0 ones do.
    assert_eq!(
        normalize_terminal_title("a\u{80}b\u{9f}c\u{85}d"),
        "a b c d"
    );
    // Bidirectional marks and overrides are removed, so that a title cannot be reordered.
    assert_eq!(
        normalize_terminal_title("a\u{202e}evil\u{202c} b"),
        "aevil b"
    );
    assert_eq!(
        normalize_terminal_title("\u{61c}x\u{200e}y\u{200f}z\u{2066}i\u{2069}"),
        "xyzi"
    );
    assert_eq!(normalize_terminal_title("\u{200e}"), "Ubume");
    assert_eq!(normalize_terminal_title("\u{200e}C:\\x"), "Ubume");
}
