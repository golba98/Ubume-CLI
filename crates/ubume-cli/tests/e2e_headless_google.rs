//! `src/headless/googleRegression.test.ts`, run against the built `ubume` binary with a fake
//! AGY tool: Google and its alias dispatch to AGY, legacy Gemini settings never run, failures
//! stay failures, and cancelling stops the provider and saves the interrupted session.
//!
//! The reference's six cases, in order: `google_and_its_alias_route_to_agy_with_native_models_and_history`,
//! `explicit_antigravity_cli_alias_selects_the_canonical_google_backend`,
//! `conflicting_legacy_google_commands_and_credentials_cannot_change_an_antigravity_dispatch`,
//! `legacy_only_google_selections_block_execution_until_an_explicit_antigravity_selection`,
//! `unavailable_models_expired_auth_and_missing_agy_fail_without_a_gemini_fallback` and
//! `google_cancellation_stops_agy_and_saves_the_interrupted_session`. In the reference the fifth
//! also has a level the model does not take, which no longer fails:
//! `a_level_the_model_does_not_take_is_not_sent_and_does_not_stop_the_run`.

#![cfg(unix)]

mod e2e_headless;

use std::fs;
use std::path::PathBuf;
use std::process::Stdio;

use e2e_headless::{AGY_FIXTURE, Finished, Sandbox, at, log_entries, wait_until};
use ubume_json::{Value, json};

struct Fixture {
    sandbox: Sandbox,
    agy: PathBuf,
    gemini: PathBuf,
    legacy_marker: PathBuf,
    log: PathBuf,
    pid_file: PathBuf,
}

fn fixture() -> Fixture {
    let mut sandbox = Sandbox::new();
    let root = sandbox.root().to_path_buf();
    let agy = sandbox.write_executable("agy-fixture", AGY_FIXTURE);
    let legacy_marker = root.join("legacy-was-invoked");
    let gemini = sandbox.write_executable(
        "gemini",
        &format!(
            "#!/usr/bin/env node\nrequire('node:fs').writeFileSync({}, 'invoked');\n",
            Value::String(legacy_marker.display().to_string())
        ),
    );
    let log = root.join("agy.jsonl");
    let pid_file = root.join("pid");
    sandbox.env.set(
        "CODEXA_DATA_DIR",
        &root.join("legacy").display().to_string(),
    );
    sandbox
        .env
        .set("AGY_EXECUTABLE", &agy.display().to_string());
    sandbox
        .env
        .set("GEMINI_EXECUTABLE", &gemini.display().to_string());
    sandbox
        .env
        .set("UBUME_TEST_AGY_LOG", &log.display().to_string());
    sandbox
        .env
        .set("UBUME_TEST_PID_FILE", &pid_file.display().to_string());
    // The legacy tool is also first on the search path, where a fallback would find it.
    sandbox.prepend_path(&root);
    Fixture {
        sandbox,
        agy,
        gemini,
        legacy_marker,
        log,
        pid_file,
    }
}

impl Fixture {
    fn run(&self, args: &[&str]) -> Finished {
        self.sandbox.run(args)
    }

    fn entries(&self) -> Vec<Value> {
        log_entries(&self.log)
    }

    fn legacy_ran(&self) -> bool {
        self.legacy_marker.exists()
    }
}

fn strings(value: &Value) -> Vec<String> {
    value
        .as_array()
        .expect("an array")
        .iter()
        .map(|item| item.as_str().expect("a string").to_string())
        .collect()
}

#[test]
fn google_and_its_alias_route_to_agy_with_native_models_and_history() {
    let f = fixture();
    let first = f.run(&[
        "exec",
        "--provider",
        "google",
        "--model",
        "gemini-fixture-high",
        "first turn",
        "--json",
    ]);
    assert_eq!(first.code, Some(0), "{}", first.streams());
    let result = first.json();
    assert_eq!(result["data"]["text"], "AGY_REPLY:gemini-fixture-high");
    let session = result["data"]["sessionId"].as_str().expect("a session id");
    let file = f.sandbox.snapshot_file(session);
    let mut snapshot: Value =
        ubume_json::from_str(&fs::read_to_string(&file).expect("the snapshot is saved"))
            .expect("the snapshot is JSON");
    assert_eq!(snapshot["metadata"]["providerId"], "google");
    assert_eq!(snapshot["metadata"]["backendKind"], "antigravity-cli-auth");
    snapshot["metadata"]["providerId"] = json!("antigravity");
    snapshot["metadata"]["reasoning"] = json!("high");
    fs::write(&file, ubume_json::stringify(&snapshot)).expect("the snapshot is rewritten");
    let resumed = f.run(&[
        "exec",
        "--resume",
        session,
        "--model",
        "gemini-fixture-low",
        "second turn",
        "--json",
    ]);
    assert_eq!(
        resumed.json()["data"]["text"],
        "AGY_REPLY:gemini-fixture-low"
    );
    assert_eq!(resumed.code, Some(0), "{}", resumed.streams());
    let calls = f.entries();
    assert_eq!(
        strings(&calls[0]["args"]),
        [
            "--model",
            "gemini-fixture-high",
            "--mode",
            "auto",
            "--output-format",
            "stream-json",
            "--print-timeout",
            "0",
            "-p",
            "first turn"
        ]
    );
    let history = strings(&calls[1]["args"]).pop().expect("a prompt");
    assert!(history.contains("first turn"), "{history}");
    assert!(
        history.contains("AGY_REPLY:gemini-fixture-high"),
        "{history}"
    );
    assert!(history.contains("second turn"), "{history}");
    assert!(!f.legacy_ran());
}

#[test]
fn explicit_antigravity_cli_alias_selects_the_canonical_google_backend() {
    let f = fixture();
    let result = f.run(&[
        "exec",
        "--provider",
        "antigravity",
        "--model",
        "claude-fixture",
        "alias",
        "--json",
    ]);
    assert_eq!(result.code, Some(0), "{}", result.streams());
    assert_eq!(result.json()["data"]["text"], "AGY_REPLY:claude-fixture");
    assert!(!f.legacy_ran());
}

#[test]
fn conflicting_legacy_google_commands_and_credentials_cannot_change_an_antigravity_dispatch() {
    let f = fixture();
    let original = ubume_json::stringify(&json!({
        "workspaceDefaultProviderId": "antigravity",
        "activeRoute": {
            "providerId": "antigravity",
            "modelId": "gemini-fixture-high",
            "backendKind": "antigravity-cli-auth"
        },
        "providers": {
            "google": {
                "api_key": "legacy-key",
                "command": f.gemini.display().to_string(),
                "current_model": "legacy-model"
            },
            "antigravity": {
                "antigravity_command_path": f.agy.display().to_string(),
                "current_model": "gemini-fixture-high"
            }
        }
    }));
    let providers = f.sandbox.providers_file();
    fs::write(&providers, &original).expect("settings are written");
    let result = f.run(&["exec", "migration", "--json"]);
    assert_eq!(result.code, Some(0), "{}", result.streams());
    assert_eq!(
        result.json()["data"]["text"],
        "AGY_REPLY:gemini-fixture-high"
    );
    assert_eq!(
        fs::read_to_string(&providers).expect("settings are read"),
        original,
        "loading does not rewrite credentials"
    );
    assert!(!f.legacy_ran());
}

#[test]
fn legacy_only_google_selections_block_execution_until_an_explicit_antigravity_selection() {
    let f = fixture();
    fs::write(
        f.sandbox.providers_file(),
        ubume_json::stringify(&json!({
            "workspaceDefaultProviderId": "google",
            "activeRoute": {
                "providerId": "google",
                "modelId": "gemini-fixture-high",
                "backendKind": "gemini-cli-auth"
            },
            "providers": {
                "google": { "command": f.gemini.display().to_string(), "api_key": "legacy-key" }
            }
        })),
    )
    .expect("settings are written");
    let blocked = f.run(&["exec", "blocked", "--json"]);
    assert_eq!(blocked.code, Some(3), "{}", blocked.streams());
    assert_eq!(blocked.json()["error"]["code"], "MIGRATION_REQUIRED");
    assert_eq!(f.entries().len(), 0);
    let explicit = f.run(&[
        "exec",
        "--provider",
        "google",
        "--model",
        "gemini-fixture-high",
        "chosen",
        "--json",
    ]);
    assert_eq!(explicit.code, Some(0), "{}", explicit.streams());
    assert!(!f.legacy_ran());
}

#[test]
fn a_level_the_model_does_not_take_is_not_sent_and_does_not_stop_the_run() {
    let f = fixture();
    let result = f.run(&[
        "exec",
        "--provider",
        "google",
        "--model",
        "gemini-fixture-high",
        "--reasoning",
        "ultra",
        "hello",
        "--json",
    ]);
    assert_eq!(result.code, Some(0), "{}", result.streams());
    assert_eq!(
        result.json()["data"]["text"],
        "AGY_REPLY:gemini-fixture-high"
    );
    let sent = Value::Array(f.entries()).to_string();
    assert!(sent.contains("gemini-fixture-high"), "{sent}");
    assert!(!sent.contains("ultra"), "{sent}");
}

#[test]
fn unavailable_models_expired_auth_and_missing_agy_fail_without_a_gemini_fallback() {
    let mut f = fixture();
    let unknown = f.run(&[
        "exec",
        "--provider",
        "google",
        "--model",
        "unknown",
        "blocked",
        "--json",
    ]);
    assert_ne!(unknown.code, Some(0), "{}", unknown.streams());
    let message = unknown.json()["error"]["message"]
        .as_str()
        .expect("an error message")
        .to_string();
    assert!(
        message.contains("unavailable") || message.contains("supported selector"),
        "{message}"
    );
    assert_eq!(f.entries().len(), 0);
    let auth = f.run(&[
        "exec",
        "--provider",
        "google",
        "--model",
        "claude-fixture",
        "AUTH_FAILURE",
        "--json",
    ]);
    assert_ne!(auth.code, Some(0));
    let message = auth.json()["error"]["message"]
        .as_str()
        .unwrap_or("")
        .to_string();
    assert!(message.contains("authentication expired"), "{message}");
    f.sandbox
        .env
        .set("AGY_EXECUTABLE", &f.gemini.display().to_string());
    let legacy = f.run(&[
        "exec",
        "--provider",
        "google",
        "--model",
        "gemini-fixture-high",
        "blocked",
        "--json",
    ]);
    assert_ne!(legacy.code, Some(0), "{}", legacy.streams());
    assert!(!f.legacy_ran(), "even Gemini --help is forbidden");
    f.sandbox.env.set(
        "AGY_EXECUTABLE",
        &f.sandbox.root().join("missing-agy").display().to_string(),
    );
    assert_eq!(
        f.run(&["exec", "--provider", "google", "hello", "--json"])
            .code,
        Some(3)
    );
    assert!(!f.legacy_ran());
}

#[cfg(unix)]
#[test]
fn google_cancellation_stops_agy_and_saves_the_interrupted_session() {
    let f = fixture();
    let mut command = f.sandbox.command(
        e2e_headless::Program::Port,
        &[
            "exec",
            "--provider",
            "google",
            "--model",
            "claude-fixture",
            "WAIT_FOR_INTERRUPT",
            "--json",
        ],
    );
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let child = command.spawn().expect("the program starts");
    let cli = child.id();
    let waiting = std::thread::spawn(move || child.wait_with_output().expect("the program ends"));
    wait_until("AGY to start", || f.pid_file.exists());
    wait_until("AGY to write its id", || {
        fs::read_to_string(&f.pid_file).is_ok_and(|text| text.trim().parse::<u32>().is_ok())
    });
    let provider: u32 = fs::read_to_string(&f.pid_file)
        .expect("the id is readable")
        .trim()
        .parse()
        .expect("an id");
    assert!(e2e_headless::signal("INT", cli));
    let output = waiting.join().expect("the output is collected");
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert_eq!(output.status.code(), Some(130), "{stderr}");
    assert!(
        !e2e_headless::signal("0", provider),
        "provider teardown completes before the CLI returns"
    );
    let result: Value = ubume_json::from_str(&stdout).expect("stdout is JSON");
    assert_eq!(result["error"]["code"], "INTERRUPTED");
    let session = at(&result, &["data", "sessionId"])
        .as_str()
        .expect("a session id");
    let saved: Value = ubume_json::from_str(
        &fs::read_to_string(f.sandbox.snapshot_file(session)).expect("the session is saved"),
    )
    .expect("the snapshot is JSON");
    assert_eq!(saved["metadata"]["backendKind"], "antigravity-cli-auth");
    assert!(!f.legacy_ran());
}
