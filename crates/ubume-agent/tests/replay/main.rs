//! Replays the same scripted model answers through the harness under Node and through the
//! native runtime, and compares all that can be seen of them.
//!
//! `golden/agent/replay` holds what the reference did. The tests in `reference` record it again
//! and compare, wherever `UBUME_TS_ORACLE` names the reference; with `UBUME_RECORD=1` they
//! write the recordings instead. The tests in `native` compare the native runtime with them.

mod mock_model;
mod normal;
mod runtime;
mod scenario;
#[path = "../support/mod.rs"]
mod support;

use std::path::PathBuf;

use serde_json::Value;
use ubume_agent::sandbox::shell::{Backend, ShellSandbox};
use ubume_agent::sandbox::{SandboxMode, SandboxPolicy};
use ubume_core::Host;

use runtime::{Runtime, replay};
use scenario::Scenario;

fn load(name: &str) -> Scenario {
    let path = ubume_testkit::repo_root().join(format!("parity/agent/scenarios/{name}.json"));
    let text = std::fs::read_to_string(&path).unwrap();
    serde_json::from_str(&text).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

/// The system, with the sandbox its commands run in where it has two: bubblewrap leaves nothing
/// outside to write to, Landlock refuses the write, and programs word the two differently.
fn system() -> String {
    let folder = std::env::temp_dir().to_string_lossy().into_owned();
    let policy = SandboxPolicy {
        mode: SandboxMode::WorkspaceWrite,
        workspace_root: folder,
    };
    let program = env!("CARGO_BIN_EXE_ubume-agent").to_string();
    let sandbox = ShellSandbox::new(Host::current(), program);
    let confined = sandbox.confine(&policy, "replay", vec!["true".to_string()]);
    match confined.ok().and_then(|confined| confined.backend) {
        Some(Backend::Bubblewrap) => "linux-bubblewrap".to_string(),
        _ => std::env::consts::OS.to_string(),
    }
}

fn golden(name: &str, scenario: &Scenario) -> PathBuf {
    let system = if scenario.per_system {
        format!(".{}", system())
    } else {
        String::new()
    };
    ubume_testkit::golden_dir("agent").join(format!("replay/{name}{system}.json"))
}

fn check(name: &str, scenario: &Scenario, got: &Value) {
    let path = golden(name, scenario);
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    let want: Value = serde_json::from_str(&text).unwrap();
    let found = normal::differences(got, &want, 12);
    assert!(
        found.is_empty(),
        "{name} differs from the reference:\n{}",
        found.join("\n")
    );
}

fn check_reference(name: &str) {
    let Some(folder) = ubume_testkit::oracle_dir() else {
        return;
    };
    let scenario = load(name);
    let recording = replay(&Runtime::Reference(folder), &scenario);
    if std::env::var_os("UBUME_RECORD").is_some_and(|value| value == "1") {
        let path = golden(name, &scenario);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, format!("{recording}\n")).unwrap();
        return;
    }
    check(name, &scenario, &recording);
}

fn check_native(name: &str) {
    let scenario = load(name);
    check(name, &scenario, &replay(&Runtime::Native, &scenario));
}

/// One test for each scenario in a module named after the runtime.
macro_rules! scenarios {
    ($module:ident, $check:ident: $($name:ident),* $(,)?) => {
        mod $module {
            $(
                #[test]
                fn $name() {
                    super::$check(stringify!($name));
                }
            )*
        }
    };
}

scenarios!(
    reference, check_reference:
    anthropic,
    browser,
    browser_small,
    calls_and_errors,
    cancel_and_resume,
    cancel_answer,
    chat_only,
    compaction,
    escalate,
    escalate_refused,
    files,
    files_full_access,
    files_read_only,
    goals,
    hello,
    hello_small,
    instructions_and_skills,
    jobs,
    policy,
    retries,
    shell,
    shell_outside,
    start_and_stop,
    subagent,
    subagent_background,
    todo_and_plan,
    whole_answers,
    workflow,
);

scenarios!(
    native, check_native:
    anthropic,
    browser,
    browser_small,
    calls_and_errors,
    cancel_and_resume,
    cancel_answer,
    chat_only,
    compaction,
    escalate,
    escalate_refused,
    files,
    files_full_access,
    files_read_only,
    goals,
    hello,
    hello_small,
    instructions_and_skills,
    jobs,
    policy,
    retries,
    shell,
    shell_outside,
    start_and_stop,
    subagent,
    subagent_background,
    todo_and_plan,
    whole_answers,
    workflow,
);
