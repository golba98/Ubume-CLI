//! A local model in the terminal interface on the native runtime: a turn that asks before it
//! writes, seen and answered on the screen, with neither Node nor Bun on the search path. The
//! screens are those of the reference application, but for the row of the call.

#![cfg(unix)]

mod e2e_headless;

use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::Duration;

use e2e_headless::Sandbox;
use ubume_json::{Value, json};
use ubume_testkit::{LoopbackResponse, LoopbackServer, PtySession};

const PATIENCE: Duration = Duration::from_secs(30);

fn stream(delta: Value, finish: &str) -> LoopbackResponse {
    let pieces = [
        json!({ "choices": [{ "index": 0, "delta": delta, "finish_reason": null }] }),
        json!({ "choices": [{ "index": 0, "delta": {}, "finish_reason": finish }] }),
    ];
    let mut frames: Vec<String> = pieces
        .iter()
        .map(|piece| format!("data: {}\n\n", ubume_json::stringify(piece)))
        .collect();
    frames.push("data: [DONE]\n\n".to_string());
    LoopbackResponse::stream("text/event-stream", frames, Duration::ZERO)
}

/// A model that writes `made.txt` when asked, and then says how that went.
fn model() -> LoopbackServer {
    let calls = AtomicUsize::new(1);
    LoopbackServer::start(move |request| {
        if request.path.ends_with("/models") {
            return if request.path.starts_with("/api/v1/") {
                LoopbackResponse::json(
                    200,
                    &json!({ "models": [{
                        "type": "llm",
                        "key": "fixture",
                        "capabilities": { "trained_for_tool_use": true },
                        "loaded_instances": [{ "id": "fixture", "config": { "context_length": 32768 } }]
                    }] }),
                )
            } else {
                LoopbackResponse::json(200, &json!({ "data": [{ "id": "fixture" }] }))
            };
        }
        let body = request.json();
        let messages = body["messages"].as_array().expect("messages");
        let last = messages.last().expect("a message");
        if last["role"] == "tool" {
            let text = ubume_json::stringify(&last["content"]);
            let said = if text.contains("Created file") {
                "The file is there."
            } else {
                "I was not allowed to."
            };
            return stream(json!({ "content": said }), "stop");
        }
        let arguments = ubume_json::stringify(&json!({
            "file_path": "made.txt",
            "content": "made natively\n"
        }));
        stream(
            json!({ "tool_calls": [{
                "index": 0,
                "id": format!("call-{}", calls.fetch_add(1, Ordering::SeqCst)),
                "type": "function",
                "function": { "name": "write", "arguments": arguments }
            }] }),
            "tool_calls",
        )
    })
}

fn shows(session: &mut PtySession, text: &str) {
    session.wait_for(text, PATIENCE, |screen| {
        screen.viewport().iter().any(|row| row.contains(text))
    });
}

#[derive(Clone, Copy, Debug)]
enum Side<'a> {
    /// This binary alone, with neither Node nor Bun to be found.
    Native,
    /// The reference application.
    Reference(&'a Path),
}

/// The screen without what a measurement put there: how long a tool took.
fn rows(session: &mut PtySession) -> Vec<String> {
    session
        .screen()
        .viewport()
        .iter()
        .map(|row| {
            let trimmed = row.trim_end();
            match trimmed.rsplit_once("  ") {
                Some((rest, time))
                    if rest.trim_start().starts_with(['✓', '✕'])
                        && time.starts_with(|first: char| first.is_ascii_digit())
                        && time.ends_with('s') =>
                {
                    format!("{rest}  <time>")
                }
                _ => trimmed.to_string(),
            }
        })
        .collect()
}

/// The reference's screen as this application draws it: a call that needed an approval is one
/// row there and two in the reference, the agent's, ticked even when the call was refused, and
/// the approval's (DIVERGENCES 96). The conversation ends two rows higher for it.
fn with_one_row_for_the_call(mut rows: Vec<String>) -> Vec<String> {
    let Some(at) = rows
        .iter()
        .position(|row| row == "✓ write made.txt  <time>")
    else {
        return rows;
    };
    let taken: Vec<String> = rows.drain(at + 1..at + 3).collect();
    match taken[1].as_str() {
        "✓ write  <time>" => {}
        "✕  · Permission denied write" => {
            rows[at] = "✕  · Permission denied write made.txt  <time>".to_string();
        }
        other => panic!("not the row of the approval: {other}"),
    }
    let composer = rows.iter().rposition(|row| row.starts_with('╭'));
    let composer = composer.expect("the composer");
    rows.splice(composer..composer, [String::new(), String::new()]);
    rows
}

/// Refuses a file, allows it once, allows it for the run, and returns the screen at every
/// question and after every answer.
fn screens(side: Side) -> Vec<Vec<String>> {
    let server = model();
    let mut sandbox = Sandbox::new();
    sandbox.env.pick_high_level();
    match side {
        Side::Native => sandbox.install_without_node(),
        Side::Reference(_) => {}
    }
    sandbox.env.set("UBUME_BROWSER_ENABLED", "0");
    sandbox.env.set("UBUME_CHANNEL", "local-dev");
    fs::write(
        sandbox.providers_file(),
        ubume_json::stringify(&json!({
            "activeRoute": { "providerId": "local", "modelId": "fixture", "localBackend": "lm-studio" },
            "providers": { "local": { "baseUrl": format!("{}/v1", server.url()) } }
        })),
    )
    .expect("settings are written");
    let made = sandbox.workspace().join("made.txt");
    let (program, args) = match side {
        Side::Reference(oracle) => (
            sandbox.root().join("bin/node"),
            vec![oracle.join("bin/ubume.js").display().to_string()],
        ),
        _ => (sandbox.binary.clone().expect("the binary"), Vec::new()),
    };
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let mut session = PtySession::spawn_in(
        &program,
        &args,
        &sandbox.env.vars(),
        Some(&sandbox.workspace()),
        100,
        60,
    );
    shows(&mut session, "Ask Ubume");
    session.settle(Duration::from_millis(1500));
    let mut seen = Vec::new();
    for (key, answer) in [
        ("3", "No action confirmed"),
        ("1", "The file is there."),
        ("2", "The file is there."),
    ] {
        let _ = fs::remove_file(&made);
        session.send(b"/clear");
        session.settle(Duration::from_millis(300));
        session.send(b"\r");
        session.settle(Duration::from_millis(1000));
        session.send(b"make the file");
        session.settle(Duration::from_millis(300));
        session.send(b"\r");
        shows(&mut session, "LOCAL MODEL PERMISSION");
        session.settle(Duration::from_millis(500));
        assert!(!made.exists(), "{side:?}: written before the answer");
        seen.push(rows(&mut session));
        session.send(key.as_bytes());
        shows(&mut session, answer);
        shows(&mut session, "Ask Ubume");
        session.settle(Duration::from_millis(1500));
        seen.push(rows(&mut session));
        let written = fs::read_to_string(&made).ok();
        let wanted = (key != "3").then_some("made natively\n");
        assert_eq!(written.as_deref(), wanted, "{side:?}: after {key}");
    }
    session.send(b"/exit");
    session.settle(Duration::from_millis(300));
    session.send(b"\r");
    assert_eq!(session.wait_exit(PATIENCE), 0, "{side:?}");
    // The runtime went with it: nothing still runs from this sandbox.
    let root = sandbox.root().display().to_string();
    e2e_headless::wait_until("the end of every process", || {
        let listed = Command::new("ps")
            .args(["-axww", "-o", "command="])
            .output()
            .expect("ps runs")
            .stdout;
        !String::from_utf8_lossy(&listed).contains(&root)
    });
    seen
}

#[test]
fn approvals_look_and_work_alike_without_node_or_bun() {
    // Each side has a home of its own, so they can run side by side.
    let oracle = ubume_testkit::oracle_dir();
    thread::scope(|scope| {
        let native = scope.spawn(|| screens(Side::Native));
        let others: Vec<_> = oracle
            .iter()
            .flat_map(|oracle| [Side::Reference(oracle)])
            .map(|side| (side, scope.spawn(move || screens(side))))
            .collect();
        let native = native.join().expect("the native runtime works");
        for (side, other) in others {
            let other = other.join().expect("the other side works");
            let other: Vec<_> = other.into_iter().map(with_one_row_for_the_call).collect();
            let differing: Vec<String> = native
                .iter()
                .zip(&other)
                .enumerate()
                .filter(|(_, (native, other))| native != other)
                .map(|(stop, (native, other))| {
                    let (native, other) = (native.join("\n"), other.join("\n"));
                    format!("stop {stop}, native:\n{native}\n{side:?}:\n{other}")
                })
                .collect();
            assert!(differing.is_empty(), "{}", differing.join("\n"));
        }
    });
}
