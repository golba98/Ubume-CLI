//! `ubume` as the runtime of a local model: the mode it starts itself in.

use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, Command, Stdio};

use ubume_json::{Value, json};
use ubume_testkit::IsolatedEnv;

/// Starts the runtime with the settings Ubume passes.
fn start(env: &IsolatedEnv, extra: &[(&str, &str)]) -> Child {
    Command::new(env!("CARGO_BIN_EXE_ubume"))
        .arg("--ubume-local-runtime")
        .env_clear()
        .envs(env.vars())
        .envs([
            ("DSH_PERMISSION_MODE", "workspace-write"),
            ("UBUME_DSH_APPROVAL_POLICY", "ask"),
            ("UBUME_DSH_PROTOCOL", "openai-completions"),
            ("UBUME_DSH_BASE_URL", "http://127.0.0.1:9/v1"),
            ("UBUME_DSH_API_KEY", "test-key"),
            ("UBUME_DSH_MODEL", "fixture"),
            ("UBUME_DSH_CONTEXT_WINDOW", "32768"),
            ("UBUME_DSH_MAX_TOKENS", "4096"),
            ("UBUME_DSH_STREAMING", "1"),
            ("UBUME_DSH_TOOLS", "1"),
            ("UBUME_DSH_VISION", "0"),
        ])
        .env("DSH_HOME", env.home().join("dsh"))
        .envs(extra.iter().copied())
        .current_dir(env.project())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}

fn stderr_of(child: &mut Child) -> String {
    let mut text = String::new();
    child
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut text)
        .unwrap();
    text
}

#[test]
fn it_answers_ubume_and_ends_when_asked() {
    let env = IsolatedEnv::new();
    let mut child = start(&env, &[]);
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let mut memory = None;
    let mut ask = |id: u64, method: &str| -> Value {
        let request = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": {} });
        writeln!(input, "{}", ubume_json::stringify(&request)).unwrap();
        loop {
            let mut line = String::new();
            assert_ne!(output.read_line(&mut line).unwrap(), 0, "it ended early");
            let message = ubume_json::parse(&line).unwrap();
            if message.get("id").is_some() {
                assert_eq!(message["id"], id);
                return message;
            }
            assert_eq!(message["method"], "harness.memory");
            memory = message["params"]["rssBytes"].as_u64();
        }
    };
    assert_eq!(
        ask(1, "initialize")["result"]["serverInfo"]["name"],
        "ubume-local-harness-runtime"
    );
    assert_eq!(
        ask(2, "no/such")["error"]["message"],
        "Unknown Ubume Local Harness method: no/such"
    );
    std::thread::sleep(std::time::Duration::from_millis(700));
    assert_eq!(ask(3, "shutdown")["result"], json!({}));
    assert!(child.wait().unwrap().success());
    if cfg!(any(target_os = "linux", target_os = "macos")) {
        assert!(
            memory.is_some_and(|bytes| bytes > 1024 * 1024),
            "{memory:?}"
        );
    }
}

#[test]
fn it_ends_when_ubume_is_gone() {
    let env = IsolatedEnv::new();
    let mut child = start(&env, &[]);
    drop(child.stdin.take());
    assert!(child.wait().unwrap().success());
}

#[test]
fn too_much_memory_ends_it_with_the_code_ubume_knows() {
    let env = IsolatedEnv::new();
    let mut child = start(&env, &[("UBUME_DSH_MAX_RSS_BYTES", "1")]);
    let input = child.stdin.take();
    let errors = stderr_of(&mut child);
    drop(input);
    assert_eq!(child.wait().unwrap().code(), Some(85));
    assert_eq!(errors, "Ubume Local Harness RAM safety limit reached.\n");
}

#[test]
fn missing_settings_stop_it_before_it_serves() {
    let env = IsolatedEnv::new();
    let mut child = start(&env, &[("DSH_PERMISSION_MODE", "anything")]);
    let input = child.stdin.take();
    let errors = stderr_of(&mut child);
    drop(input);
    assert_eq!(child.wait().unwrap().code(), Some(1));
    assert!(errors.contains("cannot start"), "{errors}");
}

#[test]
fn it_confines_commands_itself_and_never_starts_the_application_for_it() {
    let env = IsolatedEnv::new();
    for (argument, name, code) in [
        ("--ubume-landlock-run", "landlock-run: usage error: ", 125),
        ("--ubume-acl-run", "windows-acl-run: ", 127),
    ] {
        let ending = Command::new(env!("CARGO_BIN_EXE_ubume"))
            .args([argument, "--what", "--", "echo", "ran"])
            .env_clear()
            .envs(env.vars())
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&ending.stderr);
        assert_eq!(ending.status.code(), Some(code), "{stderr}");
        assert!(stderr.starts_with(name), "{stderr}");
        assert_eq!(ending.stdout, b"");
    }
}
