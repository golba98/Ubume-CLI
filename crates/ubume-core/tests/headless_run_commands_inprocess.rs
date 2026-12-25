//! The terminal command layer driven in-process: usage errors, help, the prompt on standard
//! input, interruption, and inspection argument parsing. Each command gets a world of its own
//! (a host with a throwaway data folder), so nothing here touches the real home.
#![cfg_attr(windows, allow(dead_code, unused_imports, unused_variables))]

use std::io::{Cursor, Read};
use std::sync::Arc;
use std::time::{Duration, Instant};

use tempfile::TempDir;
use ubume_core::cancel::CancelToken;
use ubume_core::clock::SystemClock;
use ubume_core::env::{Env, Platform};
use ubume_core::headless::command_result::{CommandIo, OutputStream};
use ubume_core::headless::commands::{
    CommandServices, TerminalCommandOptions, run_terminal_command,
};
use ubume_core::headless::exec_command::read_stdin_prompt;
use ubume_core::headless::inspect_commands::parse_inspection_args;
use ubume_core::host::Host;
use ubume_core::http::SystemHttp;
use ubume_core::time::Zone;
use ubume_json::Value;

struct Outcome {
    code: i32,
    stdout: String,
    stderr: String,
}

fn services(root: &TempDir, cwd: &str) -> CommandServices {
    let base = root.path().display().to_string();
    let pairs = vec![
        ("HOME".to_string(), format!("{base}/home")),
        ("UBUME_DATA_DIR".to_string(), format!("{base}/data")),
        ("UBUME_UPDATE_CHECK".to_string(), "0".to_string()),
    ];
    CommandServices {
        host: Host::new(
            Platform::Linux,
            Env::from_pairs(Platform::Linux, pairs),
            &format!("{base}/home"),
            cwd,
        ),
        http: Arc::new(SystemHttp),
        clock: Arc::new(SystemClock),
        zone: Zone::UTC,
        stdin_is_tty: false,
    }
}

fn in_process(argv: &[&str], options: TerminalCommandOptions) -> Outcome {
    let root = tempfile::Builder::new()
        .prefix("ubume-cli-inproc")
        .tempdir()
        .expect("a temporary folder");
    let cwd = root.path().display().to_string();
    let (stdout, out) = OutputStream::capture();
    let (stderr, err) = OutputStream::capture();
    let argv: Vec<String> = argv.iter().map(ToString::to_string).collect();
    let code = run_terminal_command(
        &argv,
        &services(&root, &cwd),
        CommandIo { stdout, stderr },
        options,
    );
    Outcome {
        code,
        stdout: out.text(),
        stderr: err.text(),
    }
}

fn stdin_of(chunks: Vec<Vec<u8>>) -> Option<Box<dyn Read + Send>> {
    Some(Box::new(Cursor::new(chunks.concat())))
}

fn json(text: &str) -> Value {
    ubume_json::from_str(text).expect("a JSON envelope")
}

#[test]
fn usage_errors_exit_2_with_json_on_stdout_and_text_on_stderr() {
    let cwd = tempfile::tempdir().expect("a folder");
    let cwd = cwd.path().display().to_string();
    let cases: Vec<(Vec<String>, &str, String)> = vec![
        (
            vec!["bogus".into()],
            "bogus",
            "Unknown command: bogus".into(),
        ),
        (
            vec!["status".into(), "--nope".into()],
            "status",
            "Unknown option: --nope".into(),
        ),
        (
            vec!["status".into(), "--cwd".into()],
            "status",
            "Missing value for --cwd.".into(),
        ),
        (
            vec!["status".into(), "--json=1".into()],
            "status",
            "Unexpected value for --json.".into(),
        ),
        (
            vec!["status".into(), "extra".into(), "--cwd".into(), cwd.clone()],
            "status",
            "Unexpected arguments for status.".into(),
        ),
        (
            vec!["sessions".into(), "--cwd".into(), cwd.clone()],
            "sessions",
            "Use sessions list, show ID, transcript ID, or diff ID.".into(),
        ),
        (
            vec![
                "sessions".into(),
                "list".into(),
                "extra".into(),
                "--cwd".into(),
                cwd.clone(),
            ],
            "sessions",
            "Use sessions list, show ID, transcript ID, or diff ID.".into(),
        ),
        (
            vec![
                "sessions".into(),
                "show".into(),
                "bad".into(),
                "--cwd".into(),
                cwd.clone(),
            ],
            "sessions",
            "Invalid session ID.".into(),
        ),
        (
            vec![
                "sessions".into(),
                "list".into(),
                "--turn".into(),
                "1".into(),
                "--cwd".into(),
                cwd.clone(),
            ],
            "sessions",
            "--turn and --file apply only to sessions diff.".into(),
        ),
        (
            vec![
                "models".into(),
                "--provider".into(),
                "nope".into(),
                "--cwd".into(),
                cwd.clone(),
            ],
            "models",
            "Unknown provider: nope".into(),
        ),
        (
            vec!["exec".into(), "--bogus".into()],
            "exec",
            "Unknown option for ubume exec: --bogus".into(),
        ),
    ];
    for (argv, command, message) in cases {
        let words: Vec<&str> = argv.iter().map(String::as_str).collect();
        let human = in_process(&words, TerminalCommandOptions::default());
        assert_eq!(human.code, 2, "{words:?}");
        assert_eq!(human.stdout, "", "{words:?}");
        assert_eq!(human.stderr, format!("{message}\n"), "{words:?}");

        let mut with_json = words.clone();
        with_json.push("--json");
        let machine = in_process(&with_json, TerminalCommandOptions::default());
        assert_eq!(machine.code, 2, "{with_json:?}");
        assert_eq!(machine.stderr, "", "{with_json:?}");
        assert_eq!(
            json(&machine.stdout),
            ubume_json::json!({
                "schemaVersion": 1,
                "command": command,
                "ok": false,
                "data": null,
                "error": { "code": "USAGE", "message": message },
            })
        );
        assert_eq!(machine.stdout.split('\n').count(), 2, "one envelope line");
    }
    let missing = in_process(
        &["sessions", "show", "chat_missing", "--cwd", &cwd, "--json"],
        TerminalCommandOptions::default(),
    );
    assert_eq!(missing.code, 3);
    assert_eq!(
        json(&missing.stdout)["error"],
        ubume_json::json!({
            "code": "UNAVAILABLE",
            "message": "Session chat_missing could not be loaded.",
        })
    );
    let leading = in_process(&["--json", "bogus"], TerminalCommandOptions::default());
    assert_eq!(leading.code, 2);
    assert_eq!(json(&leading.stdout)["command"], "bogus");
}

#[test]
fn help_is_available_in_human_and_json_form_from_every_entry_spelling() {
    for argv in [
        vec![],
        vec!["help"],
        vec!["--help"],
        vec!["-h"],
        vec!["exec", "--help"],
        vec!["status", "-h"],
    ] {
        let human = in_process(&argv, TerminalCommandOptions::default());
        assert_eq!(human.code, 0, "{argv:?}");
        assert!(human.stdout.starts_with("Ubume "), "{argv:?}");
        assert!(human.stdout.contains("\nUsage:"), "{argv:?}");
        assert!(
            !human.stdout.ends_with("\n\n"),
            "help is trimmed before printing"
        );
    }
    let machine = in_process(&["--json"], TerminalCommandOptions::default());
    assert_eq!(machine.code, 0);
    let envelope = json(&machine.stdout);
    assert_eq!(envelope["command"], "help");
    assert_eq!(envelope["ok"], true);
    assert!(
        envelope["data"]["help"]
            .as_str()
            .is_some_and(|help| help.contains("ubume exec --stdin"))
    );
}

#[test]
fn stdin_prompts_reject_empty_oversized_and_non_utf8_input() {
    let empty = in_process(
        &["exec", "--stdin", "--json"],
        TerminalCommandOptions {
            cancel: None,
            stdin: stdin_of(vec![b" \n".to_vec()]),
        },
    );
    assert_eq!(empty.code, 2);
    assert_eq!(
        json(&empty.stdout)["error"]["message"],
        "Stdin prompt is empty."
    );

    let oversized = in_process(
        &["exec", "--stdin", "--json"],
        TerminalCommandOptions {
            cancel: None,
            stdin: stdin_of(vec![
                vec![b'a'; 4 * 1024 * 1024],
                vec![b'a'; 4 * 1024 * 1024 + 1],
            ]),
        },
    );
    assert_eq!(oversized.code, 2);
    assert_eq!(
        json(&oversized.stdout)["error"]["message"],
        "Stdin prompt exceeds 8 MiB."
    );

    let invalid = in_process(
        &["exec", "--stdin", "--json"],
        TerminalCommandOptions {
            cancel: None,
            stdin: stdin_of(vec![vec![0xff, 0xfe]]),
        },
    );
    assert_eq!(invalid.code, 1);
    assert_eq!(json(&invalid.stdout)["error"]["code"], "FAILED");
}

#[test]
fn an_aborted_signal_turns_an_otherwise_successful_command_into_an_interruption() {
    let cancel = CancelToken::new();
    cancel.cancel();
    let result = in_process(
        &["help", "--json"],
        TerminalCommandOptions {
            cancel: Some(cancel),
            stdin: None,
        },
    );
    assert_eq!(result.code, 130);
    let envelope = json(&result.stdout);
    assert_eq!(envelope["ok"], false);
    assert_eq!(
        envelope["error"],
        ubume_json::json!({ "code": "INTERRUPTED", "message": "Command interrupted." })
    );
}

/// A reader that never produces anything, as an idle terminal or pipe does.
struct Idle;

impl Read for Idle {
    fn read(&mut self, _buffer: &mut [u8]) -> std::io::Result<usize> {
        loop {
            std::thread::park();
        }
    }
}

#[test]
fn a_command_interrupts_idle_stdin_without_waiting_for_another_chunk() {
    let cancel = CancelToken::new();
    let trigger = cancel.clone();
    let canceller = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(50));
        trigger.cancel();
    });
    let started = Instant::now();
    let result = in_process(
        &["exec", "--stdin", "--json"],
        TerminalCommandOptions {
            cancel: Some(cancel),
            stdin: Some(Box::new(Idle)),
        },
    );
    canceller.join().expect("the canceller finishes");
    assert!(started.elapsed() < Duration::from_secs(1));
    assert_eq!(result.code, 130);
    assert_eq!(json(&result.stdout)["error"]["code"], "INTERRUPTED");
}

#[test]
fn an_already_cancelled_signal_interrupts_idle_stdin_at_once() {
    let cancel = CancelToken::new();
    cancel.cancel();
    let result = in_process(
        &["exec", "--stdin", "--json"],
        TerminalCommandOptions {
            cancel: Some(cancel),
            stdin: Some(Box::new(Idle)),
        },
    );
    assert_eq!(result.code, 130);
    assert_eq!(json(&result.stdout)["error"]["code"], "INTERRUPTED");
}

#[test]
fn stdin_prompts_keep_surrounding_whitespace_across_chunks() {
    struct Chunks(Vec<&'static [u8]>);
    impl Read for Chunks {
        fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
            if self.0.is_empty() {
                return Ok(0);
            }
            let chunk = self.0.remove(0);
            buffer[..chunk.len()].copy_from_slice(chunk);
            Ok(chunk.len())
        }
    }
    let text =
        read_stdin_prompt(Box::new(Chunks(vec![b"  hello ", b"world\n"])), None).expect("a prompt");
    assert_eq!(text, "  hello world\n");
}

#[test]
fn inspection_argument_parsing_separates_flags_values_and_positionals() {
    let parsed = parse_inspection_args(
        "sessions",
        &["diff", "chat_1", "--turn=2", "--file", "a.ts", "--json"],
    )
    .expect("arguments parse");
    assert_eq!(parsed.positional, ["diff", "chat_1"]);
    let mut values: Vec<(String, String)> = parsed
        .values
        .iter()
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    values.sort();
    assert_eq!(
        values,
        [
            ("--file".to_string(), "a.ts".to_string()),
            ("--turn".to_string(), "2".to_string())
        ]
    );
    let mut flags: Vec<&String> = parsed.flags.iter().collect();
    flags.sort();
    assert_eq!(flags, ["--json"]);
    let unknown = parse_inspection_args("status", &["--probe"]).expect_err("an unknown option");
    assert!(unknown.message().contains("Unknown option: --probe"));
    let missing =
        parse_inspection_args("models", &["--provider", "--json"]).expect_err("a missing value");
    assert!(missing.message().contains("Missing value"));
}

/// A world over one real workspace folder, for the tests that need files on disk.
struct Project {
    root: TempDir,
    workspace: String,
    extra_env: Vec<(String, String)>,
}

impl Project {
    fn new() -> Project {
        let root = tempfile::Builder::new()
            .prefix("ubume-cli-project")
            .tempdir()
            .expect("a temporary folder");
        let workspace = std::fs::canonicalize(root.path())
            .expect("a canonical root")
            .join("ws");
        std::fs::create_dir_all(&workspace).expect("a workspace");
        Project {
            workspace: workspace.display().to_string(),
            root,
            extra_env: Vec::new(),
        }
    }

    fn host(&self) -> Host {
        let base = std::fs::canonicalize(self.root.path())
            .expect("a canonical root")
            .display()
            .to_string();
        let mut pairs = vec![
            ("HOME".to_string(), format!("{base}/home")),
            ("UBUME_DATA_DIR".to_string(), format!("{base}/data")),
            ("UBUME_UPDATE_CHECK".to_string(), "0".to_string()),
        ];
        pairs.extend(self.extra_env.iter().cloned());
        Host::new(
            Platform::Linux,
            Env::from_pairs(Platform::Linux, pairs),
            &format!("{base}/home"),
            &self.workspace,
        )
    }

    fn run(&self, argv: &[&str]) -> Outcome {
        let services = CommandServices {
            host: self.host(),
            http: Arc::new(SystemHttp),
            clock: Arc::new(SystemClock),
            zone: Zone::UTC,
            stdin_is_tty: false,
        };
        let (stdout, out) = OutputStream::capture();
        let (stderr, err) = OutputStream::capture();
        let argv: Vec<String> = argv.iter().map(ToString::to_string).collect();
        let code = run_terminal_command(
            &argv,
            &services,
            CommandIo { stdout, stderr },
            TerminalCommandOptions::default(),
        );
        Outcome {
            code,
            stdout: out.text(),
            stderr: err.text(),
        }
    }
}

/// Installs a Codex-shaped fake executable and points `CODEX_EXECUTABLE` at it, quoted when
/// `quoted` is set.
#[cfg(unix)]
fn install_codex_fixture(project: &mut Project, quoted: bool) {
    install_codex_fixture_answering(project, quoted, "fixture final answer");
}

/// [`install_codex_fixture`] with a chosen final answer.
#[cfg(unix)]
fn install_codex_fixture_answering(project: &mut Project, quoted: bool, answer: &str) {
    let script = project.root.path().join("codex-fixture.sh");
    std::fs::write(
        &script,
        "#!/bin/sh\n\
         case \"$1\" in\n\
           --version) echo fixture 1.0; exit 0;;\n\
           login|auth) echo '{\"loggedIn\":true}'; exit 0;;\n\
         esac\n\
         cat >/dev/null\n\
         echo '{\"type\":\"item.completed\",\"item\":{\"id\":\"a\",\"type\":\"agent_message\",\"text\":\"ANSWER\"}}'\n\
         echo '{\"type\":\"turn.completed\"}'\n",
    )
    .expect("a fake provider");
    let body = std::fs::read_to_string(&script).expect("the fake provider");
    std::fs::write(&script, body.replace("ANSWER", answer)).expect("a fake provider");
    ubume_testkit::make_executable(&script);
    let path = script.display().to_string();
    let value = if quoted { format!("\"{path}\"") } else { path };
    project
        .extra_env
        .push(("CODEX_EXECUTABLE".to_string(), value));
}

#[test]
#[cfg(unix)]
fn pending_restore_journals_are_inspectable_and_block_new_execution() {
    let mut project = Project::new();
    install_codex_fixture(&mut project, false);
    let journal_dir = format!(
        "{}/checkpoints/chat_interrupted",
        ubume_core::workspace::app_data::resolve_ubume_workspace_data_dir(
            &project.host(),
            &project.workspace,
            false
        )
    );
    std::fs::create_dir_all(&journal_dir).expect("a journal folder");
    std::fs::write(
        format!("{journal_dir}/restore.json"),
        r#"{"version":1,"operations":[]}"#,
    )
    .expect("a journal");
    let status = project.run(&["status", "--json"]);
    assert_eq!(status.code, 0);
    assert_eq!(
        json(&status.stdout)["data"]["pendingRecoverySessions"],
        ubume_json::json!(["chat_interrupted"])
    );
    let blocked = project.run(&["exec", "hello", "--json"]);
    assert_eq!(blocked.code, 3);
    assert!(
        blocked.stdout.contains("Pending file recovery"),
        "{}",
        blocked.stdout
    );
}

#[test]
#[cfg(unix)]
fn an_explicit_quoted_executable_path_stays_usable_in_headless_execution() {
    let mut project = Project::new();
    install_codex_fixture(&mut project, true);
    let result = project.run(&["exec", "hello", "--no-save", "--json"]);
    assert_eq!(result.code, 0, "{}", result.stderr);
    assert_eq!(json(&result.stdout)["data"]["text"], "fixture final answer");
}

/// Whatever the provider says, a secret of the environment never reaches standard output,
/// standard error or the JSON envelope.
#[test]
#[cfg(unix)]
fn exec_output_never_shows_secrets_in_human_or_json_form() {
    for json_output in [false, true] {
        let mut project = Project::new();
        install_codex_fixture_answering(
            &mut project,
            false,
            "the key is env-secret-value-77 and Bearer abcdef123456",
        );
        project.extra_env.push((
            "UBUME_TEST_API_KEY".to_string(),
            "env-secret-value-77".to_string(),
        ));
        let mut argv = vec!["exec", "hello", "--no-save"];
        if json_output {
            argv.push("--json");
        }
        let result = project.run(&argv);
        assert_eq!(result.code, 0, "{}", result.stderr);
        for shown in [&result.stdout, &result.stderr] {
            assert!(!shown.contains("env-secret-value-77"), "{shown}");
            assert!(!shown.contains("abcdef123456"), "{shown}");
        }
        if json_output {
            assert_eq!(
                json(&result.stdout)["data"]["text"],
                "the key is [redacted] and Bearer [redacted]"
            );
        } else {
            assert!(
                result
                    .stdout
                    .contains("the key is [redacted] and Bearer [redacted]"),
                "{}",
                result.stdout
            );
        }
    }
}
