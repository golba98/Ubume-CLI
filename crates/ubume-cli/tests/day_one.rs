//! Day-one gate: the binary and a pseudo-terminal work from a path with a space.

use std::io::Read;
use std::process::Command;

use portable_pty::{CommandBuilder, PtySize, native_pty_system};

const BIN: &str = env!("CARGO_BIN_EXE_ubume");

#[test]
fn version_matches_the_typescript_launcher() {
    let output = Command::new(BIN)
        .arg("--version")
        .output()
        .expect("binary runs");
    assert!(output.status.success());
    assert_eq!(String::from_utf8_lossy(&output.stdout), "0.1.18\n");
}

#[test]
fn binary_runs_inside_a_pseudo_terminal() {
    let pair = native_pty_system()
        .openpty(PtySize {
            rows: 24,
            cols: 80,
            pixel_width: 0,
            pixel_height: 0,
        })
        .expect("pty opens");
    let mut command = CommandBuilder::new(BIN);
    command.arg("--version");
    let mut child = pair
        .slave
        .spawn_command(command)
        .expect("binary spawns in the pty");
    drop(pair.slave);
    let mut reader = pair.master.try_clone_reader().expect("pty reader");
    let mut seen = String::new();
    let _ = reader.read_to_string(&mut seen);
    assert!(child.wait().expect("child exits").success());
    assert!(seen.contains("0.1.18"), "pty output was {seen:?}");
}

/// What the binary does with `args` in `env`: exit code, standard output, standard error.
fn run_binary(env: &ubume_testkit::IsolatedEnv, args: &[&str]) -> (i32, String, String) {
    let output = Command::new(BIN)
        .args(args)
        .env_clear()
        .envs(env.vars())
        .current_dir(env.project())
        .output()
        .expect("binary runs");
    (
        output.status.code().expect("an exit code"),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

#[test]
fn launcher_answers_come_from_the_binary() {
    let env = ubume_testkit::IsolatedEnv::new();
    let (code, stdout, stderr) = run_binary(&env, &["--help"]);
    assert_eq!((code, stderr.as_str()), (0, ""));
    assert!(
        stdout.starts_with("ubume 0.1.18\n\nUsage:\n  ubume\n"),
        "{stdout}"
    );
    assert!(
        stdout.ends_with("  /exit                   Exit the interactive UI.\n\n"),
        "{stdout}"
    );

    let (code, stdout, stderr) = run_binary(&env, &["--cwd", "missing", "--json", "doctor"]);
    let missing = env.project().join("missing");
    assert_eq!(code, 2);
    assert_eq!(stderr, "");
    assert_eq!(
        stdout,
        format!(
            "{{\"schemaVersion\":1,\"command\":\"doctor\",\"ok\":false,\"data\":null,\"error\":{{\"code\":\"USAGE\",\"message\":\"Invalid --cwd: ENOENT: no such file or directory, lstat '{}'\"}}}}\n",
            missing.display()
        )
    );

    let (code, stdout, stderr) = run_binary(&env, &["browser", "uninstall"]);
    assert_eq!(
        (code, stdout.as_str(), stderr.as_str()),
        (2, "", "Usage: ubume browser install\n")
    );
}

/// The test binary is a debug build, so it must refuse to start the application anywhere
/// but a test sandbox, before reading or writing anything.
#[test]
fn a_development_build_refuses_to_start_outside_a_sandbox() {
    let sandbox = ubume_testkit::IsolatedEnv::new();
    let (code, _, stderr) = run_binary(&sandbox, &["exec", "x"]);
    assert_eq!(code, 3, "it starts, and finds no provider: {stderr}");
    assert!(
        !stderr.contains("development build"),
        "a sandbox is accepted: {stderr}"
    );

    for broken in [
        "UBUME_DEV_SANDBOX",
        "UBUME_DATA_DIR",
        "HOME",
        "CODEX_HOME",
        "VIBE_HOME",
    ] {
        let mut env = ubume_testkit::IsolatedEnv::new();
        env.unset(broken);
        for args in [&["exec", "x"][..], &["hello"][..], &[][..]] {
            let (code, stdout, stderr) = run_binary(&env, args);
            assert_eq!(code, 1, "{broken} {args:?}");
            assert_eq!(stdout, "");
            assert!(
                stderr.starts_with(
                    "ubume: this is a development build and will not touch real data.\n"
                ),
                "{broken} {args:?}: {stderr}"
            );
        }
        // Nothing was created anywhere the application keeps data.
        for folder in ["data", "plans", "codex", "claude", "vibe"] {
            let path = env.root().join(folder);
            let entries = std::fs::read_dir(&path)
                .map(|entries| entries.count())
                .unwrap_or(0);
            assert_eq!(entries, 0, "{} was written to", path.display());
        }
    }

    let mut elsewhere = ubume_testkit::IsolatedEnv::new();
    elsewhere.set("CLAUDE_CONFIG_DIR", "/somewhere/real/.claude");
    let (code, _, stderr) = run_binary(&elsewhere, &["status"]);
    assert_eq!(code, 1);
    assert!(
        stderr
            .contains("CLAUDE_CONFIG_DIR is /somewhere/real/.claude, which is outside the sandbox"),
        "{stderr}"
    );
}

/// What the binary prints and exits with when run on a pseudo-terminal in `env`.
fn run_in_terminal(env: &ubume_testkit::IsolatedEnv, args: &[&str]) -> (u32, String) {
    let pair = native_pty_system()
        .openpty(PtySize {
            rows: 24,
            cols: 200,
            pixel_width: 0,
            pixel_height: 0,
        })
        .expect("pty opens");
    let mut command = CommandBuilder::new(BIN);
    command.args(args);
    command.env_clear();
    for (name, value) in env.vars() {
        command.env(name, value);
    }
    command.cwd(env.project());
    let mut child = pair
        .slave
        .spawn_command(command)
        .expect("binary spawns in the pty");
    drop(pair.slave);
    let mut reader = pair.master.try_clone_reader().expect("pty reader");
    let mut seen = String::new();
    let _ = reader.read_to_string(&mut seen);
    let code = child.wait().expect("child exits").exit_code();
    (code, seen.replace("\r\n", "\n"))
}

/// The checks the interface makes before it draws anything are made by the binary, with the
/// reference's messages and exit code.
#[test]
fn the_interface_refuses_to_start_where_it_cannot_run() {
    // Without a terminal on either end.
    let env = ubume_testkit::IsolatedEnv::new();
    let (code, stdout, stderr) = run_binary(&env, &[]);
    assert_eq!(
        (code, stdout.as_str(), stderr.as_str()),
        (1, "", "This UI requires an interactive terminal.\n")
    );

    // On a terminal that cannot draw it.
    let mut dumb = ubume_testkit::IsolatedEnv::new();
    dumb.set("TERM", "dumb");
    let (code, seen) = run_in_terminal(&dumb, &[]);
    assert_eq!(code, 1, "{seen:?}");
    assert_eq!(
        seen,
        "This terminal does not support the VT control sequences required by the Ubume UI. Use a VT-compatible terminal such as Windows Terminal or the VS Code terminal.\n"
    );

    // With launch arguments it cannot use, and the debug lines asked for.
    let mut debug = ubume_testkit::IsolatedEnv::new();
    debug.set("TERM", "xterm-256color");
    debug.set("UBUME_DEBUG_LAUNCH", "1");
    let (code, seen) = run_in_terminal(&debug, &["--resume"]);
    assert_eq!(code, 1, "{seen:?}");
    let lines: Vec<&str> = seen.lines().collect();
    assert_eq!(lines.len(), 3, "{seen:?}");
    assert!(
        lines[0].starts_with("[ubume:launch] resolved launch mode mode=\"interactive-ui\""),
        "{seen:?}"
    );
    assert_eq!(
        lines[1],
        "[ubume:launch] {\"phase\":\"startApp\",\"resolvedLaunchMode\":\"interactive-ui\",\"stdinIsTTY\":true,\"stdoutIsTTY\":true,\"stderrIsTTY\":true,\"TERM\":\"xterm-256color\",\"argv\":[\"--resume\"]}"
    );
    assert_eq!(lines[2], "Missing value for --resume.");
}
