//! Replays executable validation and lookup against the reference
//! (`parity/core/process_resolve.ts`) under both path flavors, with a virtual file system
//! and fake command runners: name and path validation, Windows batch checks, spawn specs,
//! `PATH` searches, and the Codex, Claude Code, Antigravity and Mistral Vibe resolvers.

use std::collections::BTreeMap;
use std::sync::Mutex;

use serde::Deserialize;
use serde_json::{Value, json};
use ubume_core::executables::antigravity_executable::{VerifyAgyOptions, verify_agy_executable};
use ubume_core::executables::codex_executable::resolve_codex_executable;
use ubume_core::executables::executable_resolver::{
    AgyResolveOptions, CachedExecutableOptions, ExecutableResolverOptions, VibeResolveOptions,
    build_spawn_spec, build_spawn_spec_with, find_executable, first_output_line,
    resolve_agy_executable, resolve_claude_executable, resolve_executable, resolve_vibe_executable,
};
use ubume_core::process::command_runner::{CommandResult, CommandSpec, CommandStatus};
use ubume_core::process::process_validation::{
    ExecutableValidationOptions, FileProbe, normalize_executable_value,
    validate_executable_for_spawn, validate_windows_batch_argument_for_cmd,
    validate_windows_batch_executable_for_cmd,
};
use ubume_core::{Env, Host, Platform};
use ubume_testkit::{Report, load_golden};

/// A file system holding exactly the listed paths, each executable or not.
struct FakeFiles(BTreeMap<String, bool>);

impl FileProbe for FakeFiles {
    fn exists(&self, path: &str) -> bool {
        self.0.contains_key(path)
    }

    fn is_executable(&self, path: &str) -> bool {
        self.0.get(path).copied().unwrap_or(false)
    }
}

fn platform(id: &str) -> Platform {
    match id {
        "win32" => Platform::Win32,
        "darwin" => Platform::Darwin,
        "linux" => Platform::Linux,
        other => panic!("unknown platform {other}"),
    }
}

fn host(platform: Platform, env: &BTreeMap<String, String>, cwd: &str) -> Host {
    Host::new(platform, Env::from_pairs(platform, env), "", cwd)
}

fn outcome<T: serde::Serialize>(result: Result<T, String>) -> Value {
    match result {
        Ok(value) => json!({ "ok": value }),
        Err(message) => json!({ "error": message }),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct NormalizeOptions {
    label: String,
    cwd: Option<String>,
    require_existing_path: Option<bool>,
    allow_bare_executable: Option<bool>,
}

#[derive(Deserialize)]
struct Normalize {
    raw: String,
    options: NormalizeOptions,
    files: BTreeMap<String, bool>,
    result: Value,
    spawn: Value,
}

#[derive(Deserialize)]
struct Batch {
    value: String,
    executable: Value,
    argument: Value,
}

#[derive(Deserialize)]
struct SpawnCase {
    executable: String,
    args: Vec<String>,
    platform: String,
    result: Value,
}

#[derive(Deserialize)]
struct Find {
    platform: String,
    env: BTreeMap<String, String>,
    command: String,
    cwd: String,
    files: BTreeMap<String, bool>,
    result: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FirstLine {
    stdout: String,
    status: String,
    exit_code: Option<i64>,
    result: Option<String>,
}

#[derive(Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
struct Answer {
    status: String,
    exit_code: Option<i64>,
    stdout: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ResolutionInput {
    cwd: Option<String>,
    configured_path: Option<String>,
    env_overrides: Option<Vec<String>>,
    command_names: Option<Vec<String>>,
    known_path_directories: Option<Vec<String>>,
    known_file_paths: Option<Vec<String>>,
    label: Option<String>,
    allow_bare_fallback: Option<bool>,
    require_resolved_file: Option<bool>,
}

#[derive(Deserialize)]
struct Resolution {
    which: String,
    platform: String,
    env: BTreeMap<String, String>,
    files: BTreeMap<String, bool>,
    answers: Vec<Answer>,
    input: ResolutionInput,
    result: Value,
    calls: Vec<Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Vibe {
    platform: String,
    env: BTreeMap<String, String>,
    cwd: Option<String>,
    answer: Answer,
    result: Value,
    calls: Vec<Value>,
    shell_calls: Vec<Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AgyCheck {
    executable: String,
    platform: String,
    status: String,
    exit_code: Option<i64>,
    stdout: String,
    stderr: String,
    result: Value,
    calls: Vec<Value>,
}

#[derive(Deserialize)]
struct Lookup {
    result: Value,
    calls: Vec<Value>,
}

#[derive(Deserialize)]
struct SystemBinaryCase {
    platform: String,
    env: BTreeMap<String, String>,
    files: BTreeMap<String, bool>,
    names: Vec<String>,
    spawn: Value,
    #[serde(rename = "where")]
    where_lookup: Lookup,
    vibe: Lookup,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Kind {
    cwd: String,
    normalize: Vec<Normalize>,
    batch: Vec<Batch>,
    spawn_specs: Vec<SpawnCase>,
    finds: Vec<Find>,
    first_lines: Vec<FirstLine>,
    resolutions: Vec<Resolution>,
    vibes: Vec<Vibe>,
    agy_checks: Vec<AgyCheck>,
    system_binaries: Vec<SystemBinaryCase>,
    hardened_finds: Vec<Find>,
}

#[derive(Deserialize)]
struct Golden {
    posix: Kind,
    win32: Kind,
}

fn result_of(answer: &Answer) -> CommandResult {
    CommandResult {
        status: CommandStatus::from_id(&answer.status).expect("a status"),
        exit_code: answer.exit_code,
        stdout: answer.stdout.clone(),
        user_message: "x".to_string(),
        ..CommandResult::completed()
    }
}

/// A number as JSON holds it after a JavaScript round trip: whole numbers are integers.
fn js_number(value: Option<f64>) -> Value {
    match value {
        Some(number) if number.fract() == 0.0 => json!(number as i64),
        Some(number) => json!(number),
        None => Value::Null,
    }
}

fn call_of(spec: &CommandSpec) -> Value {
    json!({
        "executable": spec.executable,
        "args": spec.args,
        "cwd": spec.cwd,
        "timeoutMs": js_number(spec.timeout_ms),
        "noDefaultCwd": spec
            .env
            .as_ref()
            .and_then(|env| env.get("NoDefaultCurrentDirectoryInExePath"))
            .map_or(Value::Null, |value| json!(value)),
    })
}

/// A runner that records each call and answers from `answers` in turn.
struct FakeRunner {
    answers: Vec<Answer>,
    calls: Mutex<Vec<Value>>,
}

impl FakeRunner {
    fn new(answers: &[Answer]) -> FakeRunner {
        FakeRunner {
            answers: answers.to_vec(),
            calls: Mutex::new(Vec::new()),
        }
    }

    fn run(&self, spec: CommandSpec) -> Result<CommandResult, String> {
        let mut calls = self.calls.lock().unwrap();
        calls.push(call_of(&spec));
        let index = (calls.len() - 1) % self.answers.len().max(1);
        Ok(self.answers.get(index).map_or_else(
            || CommandResult {
                status: CommandStatus::Failed,
                exit_code: Some(1),
                ..CommandResult::completed()
            },
            result_of,
        ))
    }

    fn calls(&self) -> Vec<Value> {
        self.calls.lock().unwrap().clone()
    }
}

fn replay(name: &str, kind: &Kind, default_platform: Platform) {
    let mut report = Report::default();
    let empty = BTreeMap::new();

    for case in &kind.normalize {
        let host = host(default_platform, &empty, &kind.cwd);
        let files = FakeFiles(case.files.clone());
        let options = ExecutableValidationOptions {
            label: &case.options.label,
            cwd: case.options.cwd.as_deref(),
            require_existing_path: case.options.require_existing_path,
            allow_bare_executable: case.options.allow_bare_executable,
        };
        report.check(
            || format!("normalize {:?} {:?}", case.raw, case.options.cwd),
            outcome(normalize_executable_value(
                &case.raw, &options, &host, &files,
            )),
            case.result.clone(),
        );
        report.check(
            || format!("spawn validation {:?}", case.raw),
            outcome(validate_executable_for_spawn(
                &case.raw, &options, &host, &files,
            )),
            case.spawn.clone(),
        );
    }

    for case in &kind.batch {
        report.check(
            || format!("batch executable {:?}", case.value),
            outcome(
                validate_windows_batch_executable_for_cmd(&case.value, "Windows batch executable")
                    .map(|()| Value::Null),
            ),
            case.executable.clone(),
        );
        report.check(
            || format!("batch argument {:?}", case.value),
            outcome(
                validate_windows_batch_argument_for_cmd(&case.value, "Windows batch argument")
                    .map(|()| Value::Null),
            ),
            case.argument.clone(),
        );
    }

    for case in &kind.spawn_specs {
        let host = host(default_platform, &empty, &kind.cwd);
        let got = build_spawn_spec(
            &case.executable,
            &case.args,
            platform(&case.platform),
            &host,
        )
        .map(|spec| json!({ "executable": spec.executable, "args": spec.args }));
        report.check(
            || {
                format!(
                    "spawn spec {:?} {:?} on {}",
                    case.executable, case.args, case.platform
                )
            },
            outcome(got),
            case.result.clone(),
        );
    }

    for case in &kind.finds {
        let host = host(platform(&case.platform), &case.env, &kind.cwd);
        let files = FakeFiles(case.files.clone());
        report.check(
            || {
                format!(
                    "find {:?} in {:?} with {:?}",
                    case.command, case.cwd, case.env
                )
            },
            find_executable(&case.command, &case.cwd, &host, &files),
            case.result.clone(),
        );
    }

    for case in &kind.hardened_finds {
        let host = host(platform(&case.platform), &case.env, &kind.cwd);
        let files = FakeFiles(case.files.clone());
        report.check(
            || format!("hardened find {:?} with {:?}", case.command, case.env),
            find_executable(&case.command, &case.cwd, &host, &files),
            case.result.clone(),
        );
    }

    for case in &kind.system_binaries {
        let host = host(platform(&case.platform), &case.env, &kind.cwd);
        let files = FakeFiles(case.files.clone());
        report.check(
            || format!("system spawn spec with {:?} and {:?}", case.env, case.files),
            outcome(
                build_spawn_spec_with(
                    "tool.cmd",
                    &["a".to_string()],
                    Platform::Win32,
                    &host,
                    &files,
                )
                .map(|spec| json!({ "executable": spec.executable, "args": spec.args })),
            ),
            case.spawn.clone(),
        );
        let runner = FakeRunner::new(&[]);
        let run = |spec: CommandSpec| runner.run(spec);
        let got = resolve_executable(
            &ExecutableResolverOptions {
                run_command: Some(&run),
                command_names: case.names.clone(),
                label: "t".to_string(),
                ..ExecutableResolverOptions::default()
            },
            &host,
            &files,
        );
        report.check(
            || format!("where lookup of {:?} with {:?}", case.names, case.env),
            (outcome(got), runner.calls()),
            (
                case.where_lookup.result.clone(),
                case.where_lookup.calls.clone(),
            ),
        );
        let runner = FakeRunner::new(&[]);
        let run = |spec: CommandSpec| runner.run(spec);
        let got = resolve_vibe_executable(
            VibeResolveOptions {
                platform: Some(Platform::Win32),
                run_command: Some(&run),
                ..VibeResolveOptions::default()
            },
            &host,
            &files,
        );
        report.check(
            || format!("vibe lookup with {:?}", case.env),
            (outcome(got), runner.calls()),
            (case.vibe.result.clone(), case.vibe.calls.clone()),
        );
    }

    for case in &kind.first_lines {
        let result = CommandResult {
            status: CommandStatus::from_id(&case.status).expect("a status"),
            exit_code: case.exit_code,
            stdout: case.stdout.clone(),
            ..CommandResult::completed()
        };
        report.check(
            || format!("first line {:?} {}", case.stdout, case.status),
            first_output_line(&result),
            case.result.clone(),
        );
    }

    for case in &kind.resolutions {
        let host = host(platform(&case.platform), &case.env, &kind.cwd);
        let files = FakeFiles(case.files.clone());
        let runner = FakeRunner::new(&case.answers);
        let run = |spec: CommandSpec| runner.run(spec);
        let input = &case.input;
        let got = match case.which.as_str() {
            "generic" => resolve_executable(
                &ExecutableResolverOptions {
                    run_command: Some(&run),
                    cwd: input.cwd.clone(),
                    configured_path: input.configured_path.clone(),
                    env_overrides: input.env_overrides.clone().unwrap_or_default(),
                    command_names: input.command_names.clone().unwrap_or_default(),
                    known_path_directories: input
                        .known_path_directories
                        .clone()
                        .unwrap_or_default(),
                    known_file_paths: input.known_file_paths.clone().unwrap_or_default(),
                    label: input.label.clone().unwrap_or_default(),
                    allow_bare_fallback: input.allow_bare_fallback,
                    require_resolved_file: input.require_resolved_file == Some(true),
                },
                &host,
                &files,
            ),
            "codex" => resolve_codex_executable(
                CachedExecutableOptions {
                    run_command: Some(&run),
                    cwd: input.cwd.as_deref(),
                    configured_path: input.configured_path.as_deref(),
                },
                &host,
                &files,
            ),
            "claude" => resolve_claude_executable(
                CachedExecutableOptions {
                    run_command: Some(&run),
                    cwd: input.cwd.as_deref(),
                    configured_path: input.configured_path.as_deref(),
                },
                &host,
                &files,
            ),
            "agy" => resolve_agy_executable(
                AgyResolveOptions {
                    run_command: Some(&run),
                    cwd: input.cwd.as_deref(),
                    configured_path: input.configured_path.as_deref(),
                },
                &host,
                &files,
            ),
            other => panic!("unknown resolver {other}"),
        };
        report.check(
            || {
                format!(
                    "{} resolution on {} with env {:?}, files {:?}, answers {:?}",
                    case.which,
                    case.platform,
                    case.env,
                    case.files,
                    case.answers
                        .iter()
                        .map(|answer| &answer.stdout)
                        .collect::<Vec<_>>()
                )
            },
            (outcome(got), runner.calls()),
            (case.result.clone(), case.calls.clone()),
        );
    }

    for case in &kind.vibes {
        let host = host(default_platform, &case.env, &kind.cwd);
        let runner = FakeRunner::new(std::slice::from_ref(&case.answer));
        let run = |spec: CommandSpec| runner.run(spec);
        let shell_calls = Mutex::new(Vec::new());
        let shell = |command: &str, cwd: &str, timeout_ms: Option<f64>| {
            shell_calls.lock().unwrap().push(
                json!({ "command": command, "cwd": cwd, "timeoutMs": js_number(timeout_ms) }),
            );
            Ok(result_of(&case.answer))
        };
        let got = resolve_vibe_executable(
            VibeResolveOptions {
                cwd: case.cwd.as_deref(),
                platform: Some(platform(&case.platform)),
                run_shell_command: Some(&shell),
                run_command: Some(&run),
            },
            &host,
            &FakeFiles(BTreeMap::new()),
        );
        report.check(
            || {
                format!(
                    "vibe on {} with {:?} answering {:?}",
                    case.platform, case.env, case.answer.stdout
                )
            },
            (
                outcome(got),
                runner.calls(),
                shell_calls.lock().unwrap().clone(),
            ),
            (
                case.result.clone(),
                case.calls.clone(),
                case.shell_calls.clone(),
            ),
        );
    }

    for case in &kind.agy_checks {
        let host = host(default_platform, &empty, &kind.cwd);
        let calls = Mutex::new(Vec::new());
        let run = |spec: CommandSpec| {
            calls.lock().unwrap().push(call_of(&spec));
            Ok(CommandResult {
                status: CommandStatus::from_id(&case.status).expect("a status"),
                exit_code: case.exit_code,
                stdout: case.stdout.clone(),
                stderr: case.stderr.clone(),
                user_message: "`agy` is not installed or not available on PATH.".to_string(),
                ..CommandResult::completed()
            })
        };
        let got = verify_agy_executable(
            &case.executable,
            &VerifyAgyOptions {
                cwd: kind.cwd.clone(),
                platform: Some(platform(&case.platform)),
                run_command: Some(&run),
                ..VerifyAgyOptions::default()
            },
            &host,
        )
        .map(|()| Value::Null);
        report.check(
            || {
                format!(
                    "agy check {:?} on {} with {:?}",
                    case.executable, case.platform, case.stdout
                )
            },
            (outcome(got), calls.lock().unwrap().clone()),
            (case.result.clone(), case.calls.clone()),
        );
    }

    report.finish(name);
}

#[test]
fn posix_lookups_match_the_reference() {
    let golden: Golden = load_golden("core", "process_resolve.json");
    replay("process_resolve posix", &golden.posix, Platform::Darwin);
}

#[test]
fn win32_lookups_match_the_reference() {
    let golden: Golden = load_golden("core", "process_resolve.json");
    replay("process_resolve win32", &golden.win32, Platform::Win32);
}
