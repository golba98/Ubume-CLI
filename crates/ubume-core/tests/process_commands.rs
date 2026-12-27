//! Ports `core/process/CommandRunner.test.ts`. The reference drives `node` scripts; these
//! use `/bin/sh` with its `printf` and `sleep` instead, which are the only tools the tests
//! may launch.
#![cfg_attr(windows, allow(dead_code, unused_imports, unused_variables))]

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ubume_core::process::command_runner::{
    CommandResult, CommandSpec, CommandStatus, CommandStreamHandlers, ProcessLifecycle,
    TextHandler, run_command, summarize_command_result,
};
#[cfg(unix)]
use ubume_core::process::command_runner::{ShellCommandOptions, run_shell_command};
#[cfg(unix)]
use ubume_core::process::output_capture::OutputCapture;
use ubume_core::{Env, Host, Platform};

fn make_result(stdout: &str) -> CommandResult {
    CommandResult {
        stdout: stdout.to_string(),
        started_at: 1.0,
        ended_at: 2.0,
        duration_ms: 1.0,
        user_message: "Command completed.".to_string(),
        ..CommandResult::completed()
    }
}

#[test]
fn summarizes_ripgrep_file_listings_without_flooding_the_ui() {
    let result = make_result("src/app.tsx\nsrc/ui/BottomComposer.tsx\n");
    assert_eq!(
        summarize_command_result("rg --files", &result),
        "Found 2 files."
    );
}

#[test]
fn keeps_a_concise_fallback_summary_for_generic_successful_commands() {
    let result = make_result("alpha\nbeta\ngamma\n");
    assert_eq!(
        summarize_command_result("node script.js", &result),
        "Produced 3 lines of output."
    );
}

#[test]
fn preserves_the_failure_message_for_unsuccessful_commands() {
    let result = CommandResult {
        status: CommandStatus::Failed,
        exit_code: Some(1),
        user_message: "git exited with code 1.".to_string(),
        stderr: "fatal: not a git repository".to_string(),
        ..make_result("")
    };
    assert_eq!(
        summarize_command_result("git status", &result),
        "git exited with code 1."
    );
}

/// A host whose `PATH` holds only the system folders with `sh`, `printf` and `sleep`.
fn host(cwd: &str) -> Host {
    let platform = Platform::current();
    let env = Env::from_pairs(platform, [("PATH", "/usr/bin:/bin")]);
    Host::new(platform, env, "/nonexistent-home", cwd)
}

fn shell_spec(script: &str, cwd: &str) -> CommandSpec {
    CommandSpec {
        executable: "/bin/sh".to_string(),
        args: vec!["-c".to_string(), script.to_string()],
        cwd: cwd.to_string(),
        ..CommandSpec::default()
    }
}

/// Collects streamed text into a shared string.
fn collector() -> (Arc<Mutex<String>>, TextHandler) {
    let text = Arc::new(Mutex::new(String::new()));
    let sink = Arc::clone(&text);
    (
        text,
        Box::new(move |chunk: &str| sink.lock().unwrap().push_str(chunk)),
    )
}

#[test]
fn run_command_rejects_obvious_executable_injection() {
    let error = run_command(
        CommandSpec {
            executable: "node & echo injected".to_string(),
            args: vec!["--version".to_string()],
            cwd: "/".to_string(),
            ..CommandSpec::default()
        },
        CommandStreamHandlers::default(),
        &host("/"),
    )
    .unwrap_err()
    .to_lowercase();
    assert!(
        error.contains("single executable name") || error.contains("shell metacharacters"),
        "{error}"
    );
}

#[cfg(unix)]
mod spawning {
    use super::*;

    fn temp() -> (tempfile::TempDir, String) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_string_lossy().into_owned();
        (dir, path)
    }

    /// Whether a process (or, with a negative id, a process group) still exists.
    fn alive(target: &str) -> bool {
        std::process::Command::new("/bin/sh")
            .args(["-c", &format!("kill -0 -- {target} 2>/dev/null")])
            .status()
            .is_ok_and(|status| status.success())
    }

    #[test]
    fn run_command_executes_a_direct_executable_with_argument_array() {
        let (_dir, cwd) = temp();
        let mut spec = shell_spec("printf '%s\\n' \"$1\"", &cwd);
        spec.args
            .extend(["sh".to_string(), "direct-ok".to_string()]);
        let result = run_command(spec, CommandStreamHandlers::default(), &host(&cwd))
            .unwrap()
            .wait();
        assert_eq!(result.status, CommandStatus::Completed);
        assert_eq!(result.exit_code, Some(0));
        assert_eq!(result.stdout.trim(), "direct-ok");
    }

    #[test]
    fn run_command_pipes_stdin_data_to_the_child_process() {
        let (_dir, cwd) = temp();
        let mut spec = shell_spec(
            "while IFS= read -r line; do printf '%s' \"$line\"; done",
            &cwd,
        );
        spec.stdin_data = Some("stdin-payload\n".to_string());
        let result = run_command(spec, CommandStreamHandlers::default(), &host(&cwd))
            .unwrap()
            .wait();
        assert_eq!(result.status, CommandStatus::Completed);
        assert_eq!(result.exit_code, Some(0));
        assert_eq!(result.stdout.trim(), "stdin-payload");
    }

    #[test]
    fn run_command_without_stdin_data_keeps_stdin_closed_so_children_do_not_hang() {
        let (_dir, cwd) = temp();
        let mut spec = shell_spec(
            "d=''; while IFS= read -r line; do d=\"$d$line\"; done; printf 'closed:%s' \"$d\"",
            &cwd,
        );
        spec.timeout_ms = Some(5000.0);
        let result = run_command(spec, CommandStreamHandlers::default(), &host(&cwd))
            .unwrap()
            .wait();
        assert_eq!(result.status, CommandStatus::Completed);
        assert_eq!(result.stdout.trim(), "closed:");
    }

    #[test]
    fn run_shell_command_is_the_explicit_shell_execution_path() {
        let (_dir, cwd) = temp();
        let result = run_shell_command(
            "printf 'shell-ok\\n'",
            ShellCommandOptions {
                cwd: cwd.clone(),
                ..ShellCommandOptions::default()
            },
            CommandStreamHandlers::default(),
            &host(&cwd),
        )
        .unwrap()
        .wait();
        assert_eq!(result.status, CommandStatus::Completed);
        assert_eq!(result.exit_code, Some(0));
        assert!(result.stdout.contains("shell-ok"));
    }

    /// The reference checks the order of the lifecycle calls in its source text; this checks
    /// the events a run reports, in order, for an ordinary exit, a cancel and a launch error.
    #[test]
    fn command_runner_reports_lifecycle_boundaries_for_terminal_title_reassertion() {
        let (_dir, cwd) = temp();
        let record = || {
            let events = Arc::new(Mutex::new(Vec::new()));
            let sink = Arc::clone(&events);
            let handlers = CommandStreamHandlers {
                on_process_lifecycle: Some(Box::new(move |event: ProcessLifecycle| {
                    sink.lock().unwrap().push(event);
                })),
                ..CommandStreamHandlers::default()
            };
            (events, handlers)
        };

        let (events, handlers) = record();
        let running = run_command(shell_spec("exit 0", &cwd), handlers, &host(&cwd)).unwrap();
        running.wait();
        running.stopped().wait();
        assert_eq!(
            *events.lock().unwrap(),
            [
                ProcessLifecycle::BeforeSpawn,
                ProcessLifecycle::Spawned,
                ProcessLifecycle::Exit
            ]
        );

        let (events, handlers) = record();
        let running = run_command(shell_spec("sleep 5", &cwd), handlers, &host(&cwd)).unwrap();
        running.cancel();
        assert_eq!(running.wait().status, CommandStatus::Canceled);
        running.stopped().wait();
        let seen = events.lock().unwrap().clone();
        assert_eq!(
            seen[..3],
            [
                ProcessLifecycle::BeforeSpawn,
                ProcessLifecycle::Spawned,
                ProcessLifecycle::Cancel
            ]
        );

        let (events, handlers) = record();
        let missing = format!("{cwd}/missing-tool");
        let spec = CommandSpec {
            executable: missing,
            cwd: cwd.clone(),
            ..CommandSpec::default()
        };
        let running = run_command(spec, handlers, &host(&cwd)).unwrap();
        assert_eq!(running.wait().status, CommandStatus::SpawnError);
        running.stopped().wait();
        let seen = events.lock().unwrap().clone();
        assert_eq!(seen[0], ProcessLifecycle::BeforeSpawn);
        assert!(seen.contains(&ProcessLifecycle::Error));
    }

    #[test]
    fn cancel_waits_for_an_ignoring_descendant_even_after_the_group_leader_closes() {
        let (_dir, cwd) = temp();
        let marker = format!("{cwd}/writes");
        let descendant = "trap '' TERM; i=0; while :; do i=$((i+1)); printf '%s' \"$i\" > \"$1\"; sleep 0.02; done";
        let parent = format!(
            "/bin/sh -c '{}' sh \"$1\" </dev/null >/dev/null 2>&1 & trap 'exit 0' TERM; while :; do sleep 1; done",
            descendant.replace('\'', "'\\''")
        );
        let mut spec = shell_spec(&parent, &cwd);
        spec.args.extend(["sh".to_string(), marker.clone()]);
        let running = run_command(spec, CommandStreamHandlers::default(), &host(&cwd)).unwrap();
        let group = format!("-{}", running.pid().unwrap());
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let deadline = Instant::now() + Duration::from_secs(5);
            while std::fs::metadata(&marker).is_err() {
                assert!(Instant::now() < deadline, "Descendant did not start.");
                std::thread::sleep(Duration::from_millis(20));
            }
            running.cancel();
            running.stopped().wait();
            let last = std::fs::read_to_string(&marker).unwrap();
            std::thread::sleep(Duration::from_millis(100));
            assert_eq!(
                std::fs::read_to_string(&marker).unwrap(),
                last,
                "descendant kept writing after stopped resolved"
            );
        }));
        let _ = std::process::Command::new("/bin/sh")
            .args(["-c", &format!("kill -KILL -- {group} 2>/dev/null")])
            .status();
        if let Err(panic) = outcome {
            std::panic::resume_unwind(panic);
        }
    }

    /// The system takes a moment to clear killed programs away. Whoever waits for the end of
    /// the run must not wait for ever when it is looked at in that moment.
    #[test]
    fn a_killed_tree_counts_as_stopped_although_it_still_shows() {
        let (_dir, cwd) = temp();
        let script = "trap '' TERM; for _ in 1 2 3 4 5 6 7 8; do sleep 30 & done; echo ready; wait";
        // Several at once, so that one of them is looked at in that moment.
        let runs: Vec<_> = (0..8)
            .map(|_| {
                let (seen, on_stdout) = collector();
                let handlers = CommandStreamHandlers {
                    on_stdout: Some(on_stdout),
                    ..CommandStreamHandlers::default()
                };
                let running = run_command(shell_spec(script, &cwd), handlers, &host(&cwd));
                (running.unwrap(), seen)
            })
            .collect();
        let deadline = Instant::now() + Duration::from_secs(20);
        for (running, seen) in &runs {
            while !seen.lock().unwrap().contains("ready") {
                assert!(Instant::now() < deadline, "the script did not start");
                std::thread::sleep(Duration::from_millis(5));
            }
            running.cancel();
        }
        for (running, _) in &runs {
            assert!(running.stopped().wait_timeout(Duration::from_secs(20)));
            assert_eq!(running.wait().status, CommandStatus::Canceled);
        }
    }

    const UTF8_SAMPLE: &str = "é漢字👩🏽\u{200d}💻ñ€";

    /// A script writing `bytes` in 7-byte pieces to both streams, so code points span reads.
    fn split_writer(bytes: &[u8]) -> String {
        let mut script = String::new();
        for piece in bytes.chunks(7) {
            let escaped: String = piece.iter().map(|byte| format!("\\{byte:03o}")).collect();
            script.push_str(&format!("printf '{escaped}'; printf '{escaped}' >&2\n"));
        }
        script
    }

    #[test]
    fn multibyte_characters_split_across_reads_are_decoded_exactly() {
        let (_dir, cwd) = temp();
        let expected = UTF8_SAMPLE.repeat(200);
        let (chunks, on_stdout) = collector();
        let (errors, on_stderr) = collector();
        let result = run_command(
            shell_spec(&split_writer(expected.as_bytes()), &cwd),
            CommandStreamHandlers {
                on_stdout: Some(on_stdout),
                on_stderr: Some(on_stderr),
                ..CommandStreamHandlers::default()
            },
            &host(&cwd),
        )
        .unwrap()
        .wait();
        assert_eq!(result.status, CommandStatus::Completed);
        assert_eq!(*chunks.lock().unwrap(), expected);
        assert_eq!(*errors.lock().unwrap(), expected);
        assert_eq!(result.stdout, expected);
        assert_eq!(result.stderr, expected);
    }

    /// A script writing `megabytes` MiB in 64 KiB lines, then `tail`.
    fn writer(megabytes: usize, tail: &str) -> String {
        format!(
            "i=0; while [ $i -lt {} ]; do printf '%065535d\\n' 0; i=$((i+1)); done; printf '%s' '{tail}'",
            megabytes * 16
        )
    }

    fn counter() -> (Arc<Mutex<usize>>, TextHandler) {
        let count = Arc::new(Mutex::new(0));
        let sink = Arc::clone(&count);
        (
            count,
            Box::new(move |chunk: &str| *sink.lock().unwrap() += chunk.len()),
        )
    }

    /// Prints lines of 64 KiB without end and keeps their number in the file `count`. Asked to
    /// end, it leaves the file `asked`.
    const ENDLESS: &str = "trap 'printf x > asked; exit 0' TERM; i=0; while :; do \
        printf '%065535d\\n' 0; i=$((i+1)); printf '%s' \"$i\" > count; done";

    /// Waits until the program of [`ENDLESS`] in `cwd` is held back, and returns how many lines
    /// it has written by then. Gives up at `limit` lines.
    fn lines_until_held_back(cwd: &str, limit: usize) -> usize {
        let deadline = Instant::now() + Duration::from_secs(20);
        let written = || {
            std::fs::read_to_string(format!("{cwd}/count"))
                .ok()
                .and_then(|count| count.parse::<usize>().ok())
        };
        let mut before = 0;
        loop {
            assert!(Instant::now() < deadline, "the program did not start");
            std::thread::sleep(Duration::from_millis(200));
            let now = written().unwrap_or(before);
            if now >= limit || (now > 0 && now - before < 20) {
                return now;
            }
            before = now;
        }
    }

    #[test]
    fn a_program_that_prints_without_end_waits_for_its_reader() {
        let (_dir, cwd) = temp();
        let (gate, held) = std::sync::mpsc::channel::<()>();
        let handlers = CommandStreamHandlers {
            // Held up until the gate is dropped.
            on_stdout: Some(Box::new(move |_: &str| {
                let _ = held.recv();
            })),
            ..CommandStreamHandlers::default()
        };
        let spec = CommandSpec {
            capture: OutputCapture::Bounded { max_chars: 1000.0 },
            ..shell_spec(ENDLESS, &cwd)
        };
        let running = run_command(spec, handlers, &host(&cwd)).unwrap();
        let lines = lines_until_held_back(&cwd, 1000);
        running.cancel();
        drop(gate);
        let result = running.wait_timeout(Duration::from_secs(20));
        assert_eq!(
            result.expect("the run has ended").status,
            CommandStatus::Canceled
        );
        assert!(running.stopped().wait_timeout(Duration::from_secs(20)));
        // 256 pieces of at most 64 KiB, and the few in the pipe and in the hands of the threads.
        assert!(lines <= 270, "{lines} lines of 64 KiB were taken");
    }

    #[test]
    fn a_request_to_stop_does_not_wait_behind_the_output() {
        let (_dir, cwd) = temp();
        let handled = Arc::new(AtomicUsize::new(0));
        let hurry = Arc::new(AtomicBool::new(false));
        let handlers = CommandStreamHandlers {
            on_stdout: Some({
                let (handled, hurry) = (Arc::clone(&handled), Arc::clone(&hurry));
                Box::new(move |_: &str| {
                    if !hurry.load(Ordering::Relaxed) {
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    handled.fetch_add(1, Ordering::Relaxed);
                })
            }),
            ..CommandStreamHandlers::default()
        };
        let spec = CommandSpec {
            capture: OutputCapture::Bounded { max_chars: 1000.0 },
            ..shell_spec(ENDLESS, &cwd)
        };
        let running = run_command(spec, handlers, &host(&cwd)).unwrap();
        lines_until_held_back(&cwd, 1000);
        let before = handled.load(Ordering::Relaxed);
        running.cancel();
        let deadline = Instant::now() + Duration::from_secs(20);
        while std::fs::metadata(format!("{cwd}/asked")).is_err() {
            assert!(
                Instant::now() < deadline,
                "the program was never asked to end"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        let meanwhile = handled.load(Ordering::Relaxed) - before;
        hurry.store(true, Ordering::Relaxed);
        let result = running.wait_timeout(Duration::from_secs(20));
        assert_eq!(
            result.expect("the run has ended").status,
            CommandStatus::Canceled
        );
        assert!(
            meanwhile < 100,
            "{meanwhile} pieces of output were handled before the program was asked to end"
        );
    }

    #[test]
    fn full_capture_returns_10_mb_of_streamed_output_intact_and_in_order() {
        let (_dir, cwd) = temp();
        let (streamed, on_stdout) = counter();
        let result = run_command(
            shell_spec(&writer(10, ""), &cwd),
            CommandStreamHandlers {
                on_stdout: Some(on_stdout),
                ..CommandStreamHandlers::default()
            },
            &host(&cwd),
        )
        .unwrap()
        .wait();
        assert_eq!(result.status, CommandStatus::Completed);
        assert_eq!(*streamed.lock().unwrap(), 10 * 1024 * 1024);
        assert_eq!(result.stdout.len(), 10 * 1024 * 1024);
        assert!(
            result
                .stdout
                .split('\n')
                .filter(|line| !line.is_empty())
                .all(|line| line.len() == 65535)
        );
        assert_eq!(result.omitted_output_chars, None);
    }

    #[test]
    fn bounded_capture_streams_everything_but_retains_only_head_and_tail() {
        let (_dir, cwd) = temp();
        let stress = std::env::var("UBUME_STRESS_TESTS").as_deref() == Ok("1");
        let megabytes = if stress { 100 } else { 10 };
        let (streamed, on_stdout) = counter();
        let mut spec = shell_spec(&writer(megabytes, "TAIL-MARKER"), &cwd);
        spec.capture = OutputCapture::Bounded {
            max_chars: 64.0 * 1024.0,
        };
        let result = run_command(
            spec,
            CommandStreamHandlers {
                on_stdout: Some(on_stdout),
                ..CommandStreamHandlers::default()
            },
            &host(&cwd),
        )
        .unwrap()
        .wait();
        let total = megabytes * 1024 * 1024 + "TAIL-MARKER".len();
        assert_eq!(*streamed.lock().unwrap(), total);
        assert!(result.stdout.len() < 70 * 1024);
        assert!(result.stdout.ends_with("TAIL-MARKER"));
        assert!(result.stdout.contains("characters of output omitted"));
        assert_eq!(
            result.omitted_output_chars.map(|omitted| omitted.stdout),
            Some((total - 64 * 1024) as u64)
        );
    }

    #[test]
    fn interleaved_stdout_and_stderr_keep_per_stream_order() {
        let (_dir, cwd) = temp();
        let (out, on_stdout) = collector();
        let (err, on_stderr) = collector();
        let script =
            "i=0; while [ $i -lt 50 ]; do printf 'o%s,' $i; printf 'e%s,' $i >&2; i=$((i+1)); done";
        let result = run_command(
            shell_spec(script, &cwd),
            CommandStreamHandlers {
                on_stdout: Some(on_stdout),
                on_stderr: Some(on_stderr),
                ..CommandStreamHandlers::default()
            },
            &host(&cwd),
        )
        .unwrap()
        .wait();
        let expected = |prefix: &str| {
            (0..50)
                .map(|index| format!("{prefix}{index},"))
                .collect::<String>()
        };
        assert_eq!(*out.lock().unwrap(), expected("o"));
        assert_eq!(*err.lock().unwrap(), expected("e"));
        assert_eq!(result.stdout, expected("o"));
        assert_eq!(result.stderr, expected("e"));
    }

    #[test]
    fn timeout_during_continuous_output_reports_timeout_and_stops_the_process() {
        let (_dir, cwd) = temp();
        let (streamed, on_stdout) = counter();
        let mut spec = shell_spec("while :; do printf 'tick\\n'; sleep 0.002; done", &cwd);
        spec.timeout_ms = Some(200.0);
        let running = run_command(
            spec,
            CommandStreamHandlers {
                on_stdout: Some(on_stdout),
                ..CommandStreamHandlers::default()
            },
            &host(&cwd),
        )
        .unwrap();
        let result = running.wait();
        running.stopped().wait();
        assert_eq!(result.status, CommandStatus::Timeout);
        assert!(
            *streamed.lock().unwrap() > 0,
            "partial output was streamed before the deadline"
        );
        assert!(!alive(&running.pid().unwrap().to_string()));
    }

    #[test]
    fn cancel_during_output_resolves_canceled_with_the_partial_output() {
        let (_dir, cwd) = temp();
        let (streamed, on_stdout) = collector();
        let running = run_command(
            shell_spec(
                "i=0; while :; do printf 'line %s\\n' $i; i=$((i+1)); sleep 0.002; done",
                &cwd,
            ),
            CommandStreamHandlers {
                on_stdout: Some(on_stdout),
                ..CommandStreamHandlers::default()
            },
            &host(&cwd),
        )
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !streamed.lock().unwrap().contains("line 5") {
            assert!(Instant::now() < deadline, "no output arrived");
            std::thread::sleep(Duration::from_millis(5));
        }
        running.cancel();
        let result = running.wait();
        running.stopped().wait();
        assert_eq!(result.status, CommandStatus::Canceled);
        assert!(result.stdout.starts_with("line 0\nline 1\n"));
        assert!(!alive(&running.pid().unwrap().to_string()));
    }

    #[test]
    fn unexpected_termination_keeps_an_incomplete_final_line() {
        let (_dir, cwd) = temp();
        let result = run_command(
            shell_spec("printf '{\"partial\":'; kill -KILL $$", &cwd),
            CommandStreamHandlers::default(),
            &host(&cwd),
        )
        .unwrap()
        .wait();
        assert_eq!(result.status, CommandStatus::Failed);
        assert_eq!(result.signal.as_deref(), Some("SIGKILL"));
        assert_eq!(result.stdout, "{\"partial\":");
    }
}
