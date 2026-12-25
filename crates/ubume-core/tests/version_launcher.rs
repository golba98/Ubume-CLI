//! Replays `parity/core/version_launcher.ts` and ports the cases of
//! `src/core/providerLauncher/launcher.test.ts`. Launches go to fake spawners, or to a
//! throwaway Node script standing in for a provider tool; no real provider tool is started.
#![cfg_attr(windows, allow(dead_code, unused_imports, unused_variables))]

use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;

use serde::Deserialize;
use ubume_core::process::process_validation::{FileProbe, RealFiles};
use ubume_core::provider_launcher::launcher::*;
use ubume_core::provider_launcher::types::{
    ProviderBackendType, ProviderConfig, ProviderId, ProviderLaunchCommand, ProviderRouteMode,
};
use ubume_core::{Env, Host, Platform};
use ubume_json::{Value, json};
use ubume_testkit::{FakeExecutable, Report, load_golden};

fn make_provider() -> ProviderConfig {
    ProviderConfig {
        id: ProviderId::Openai,
        display_name: "OpenAI".into(),
        current_model: "gpt-5.4".into(),
        context_length_label: None,
        context_length_source: None,
        capability_profile: None,
        backend_type: ProviderBackendType::CodexCliAuth,
        route_mode: ProviderRouteMode::InUbume,
        enabled: true,
        status_label: "Enabled".into(),
        launch_command: Some(ProviderLaunchCommand {
            executable: "codex".into(),
            args: Vec::new(),
        }),
        is_default: true,
        is_active_route: true,
        route_unavailable_reason: None,
        route_diagnostics: None,
    }
}

fn with_command(executable: &str, args: &[&str]) -> ProviderConfig {
    ProviderConfig {
        launch_command: Some(ProviderLaunchCommand {
            executable: executable.into(),
            args: args.iter().map(|arg| (*arg).to_string()).collect(),
        }),
        ..make_provider()
    }
}

/// The host the reference ran on while dumping: macOS, working in `/usr/bin`.
fn darwin_host() -> Host {
    Host::new(
        Platform::Darwin,
        Env::new(Platform::Darwin),
        "/Users/me",
        "/usr/bin",
    )
}

fn result_text(result: &ProviderLaunchResult) -> String {
    ubume_json::stringify(&ubume_json::to_value(result).unwrap())
}

// ─── Golden replay ────────────────────────────────────────────────────────────

#[derive(Deserialize)]
struct SpecCase {
    provider: ProviderConfig,
    cwd: String,
    outcome: Value,
}

#[derive(Deserialize)]
struct ExistsCase {
    path: Option<String>,
    candidate: String,
    exists: bool,
}

#[derive(Deserialize)]
struct StdinCase {
    #[serde(rename = "isRaw")]
    is_raw: bool,
    throws: bool,
    #[serde(rename = "missingSetter")]
    missing_setter: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LaunchCase {
    via_provider: bool,
    display_name: String,
    spec: ProviderLaunchSpec,
    cwd: String,
    spawn: Value,
    stdin: Option<StdinCase>,
    available: bool,
    hooks: u8,
    result: Value,
    events: Vec<String>,
    exists_asked: Vec<String>,
}

#[derive(Deserialize)]
struct Golden {
    specs: Vec<SpecCase>,
    exists: Vec<ExistsCase>,
    launches: Vec<LaunchCase>,
}

/// A terminal input that records raw-mode changes into a shared event list.
struct RecordingStdin {
    is_raw: bool,
    throws: bool,
    missing_setter: bool,
    events: Rc<RefCell<Vec<String>>>,
}

impl RawModeStream for RecordingStdin {
    fn is_raw(&self) -> bool {
        self.is_raw
    }

    fn set_raw_mode(&mut self, enabled: bool) -> Result<(), String> {
        if self.missing_setter {
            return Ok(());
        }
        let event = if enabled { "raw-on" } else { "raw-off" };
        self.events.borrow_mut().push(event.to_string());
        if self.throws {
            return Err("not a tty".into());
        }
        Ok(())
    }
}

#[cfg(unix)]
fn build_tree(root: &Path) {
    use std::os::unix::fs::{PermissionsExt, symlink};
    for dir in ["bin1", "bin2", "bin 3", "empty"] {
        std::fs::create_dir_all(root.join(dir)).unwrap();
    }
    let file = |path: &str, mode: u32| {
        std::fs::write(root.join(path), "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(root.join(path), std::fs::Permissions::from_mode(mode)).unwrap();
    };
    file("bin1/tool", 0o755);
    file("bin1/noexec", 0o644);
    file("bin1/userexec", 0o700);
    file("bin1/groupexec", 0o610);
    file("bin2/tool2", 0o755);
    file("bin2/tool.sh", 0o755);
    file("bin 3/spaced", 0o755);
    file("rootexec", 0o755);
    std::fs::create_dir(root.join("bin1/dirtool")).unwrap();
    symlink(root.join("bin1/tool"), root.join("bin2/linked")).unwrap();
    symlink(root.join("missing"), root.join("bin2/broken")).unwrap();
}

fn replay_launch(index: usize, case: &LaunchCase, report: &mut Report) {
    let host = darwin_host();
    let events = Rc::new(RefCell::new(Vec::<String>::new()));
    let asked = RefCell::new(Vec::<String>::new());
    let mut stdin = case.stdin.as_ref().map(|stdin| RecordingStdin {
        is_raw: stdin.is_raw,
        throws: stdin.throws,
        missing_setter: stdin.missing_setter,
        events: Rc::clone(&events),
    });
    let spawn_events = Rc::clone(&events);
    let spawn_case = &case.spawn;
    let spawner = move |executable: &str, args: &[String], cwd: &str| {
        // The terminal spawner never uses a shell and always shares the terminal.
        let call = json!([executable, args, cwd, false, "inherit"]);
        spawn_events
            .borrow_mut()
            .push(format!("spawn {}", ubume_json::stringify(&call)));
        if let Some(close) = spawn_case.get("close") {
            return Ok(CliExit {
                exit_code: close[0].as_i64(),
                signal: close[1].as_str().map(str::to_string),
            });
        }
        let failure = spawn_case
            .get("error")
            .or_else(|| spawn_case.get("throwSync"))
            .unwrap();
        Err(CliSpawnError {
            code: failure
                .get("code")
                .and_then(Value::as_str)
                .map(str::to_string),
            message: failure["message"].as_str().unwrap().to_string(),
        })
    };
    let command_exists = |executable: &str| {
        asked.borrow_mut().push(executable.to_string());
        case.available
    };
    let before_events = Rc::clone(&events);
    let mut before = move || before_events.borrow_mut().push("before".to_string());
    let after_events = Rc::clone(&events);
    let mut after = move || after_events.borrow_mut().push("after".to_string());
    let options = LaunchCliOptions {
        stdin: stdin.as_mut().map(|stdin| stdin as &mut dyn RawModeStream),
        before_launch: (case.hooks & 1 != 0).then_some(&mut before as &mut dyn FnMut()),
        after_launch: (case.hooks & 2 != 0).then_some(&mut after as &mut dyn FnMut()),
        spawn: Some(&spawner),
        command_exists: Some(&command_exists),
        verify_agy: None,
    };
    let result = if case.via_provider {
        let mut provider = with_command(
            &case.spec.executable,
            &case
                .spec
                .args
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>(),
        );
        provider.display_name = case.display_name.clone();
        launch_provider_cli(&provider, &case.cwd, options, &host)
    } else {
        launch_cli_command(&case.display_name, &case.spec, options, &host)
    };
    let what = |name: &str| format!("launch {index} {name}: {:?} {}", case.spec, case.spawn);
    report.check(
        || what("result"),
        result_text(&result),
        ubume_json::stringify(&case.result),
    );
    report.check(
        || what("events"),
        events.borrow().clone(),
        case.events.clone(),
    );
    report.check(
        || what("asked"),
        asked.borrow().clone(),
        case.exists_asked.clone(),
    );
}

#[cfg(unix)]
#[test]
fn launches_match_the_reference() {
    let golden: Golden = load_golden("core", "version_launcher.json");
    let mut report = Report::default();
    let host = darwin_host();
    for case in &golden.specs {
        let got = match build_provider_launch_spec(&case.provider, &case.cwd, &host) {
            Ok(spec) => ubume_json::to_value(&spec).unwrap(),
            Err(result) => ubume_json::to_value(&result).unwrap(),
        };
        report.check(
            || {
                format!(
                    "spec of {:?} in {:?}",
                    case.provider.launch_command, case.cwd
                )
            },
            ubume_json::stringify(&got),
            ubume_json::stringify(&case.outcome),
        );
    }

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap().join("tree");
    std::fs::create_dir_all(&root).unwrap();
    build_tree(&root);
    let root_text = root.to_string_lossy().into_owned();
    for case in &golden.exists {
        let env = match &case.path {
            Some(path) => Env::from_pairs(
                Platform::current(),
                [("PATH", path.replace("{root}", &root_text))],
            ),
            None => Env::new(Platform::current()),
        };
        let host = Host::new(Platform::current(), env, "/Users/me", &root_text);
        let candidate = case.candidate.replace("{root}", &root_text);
        report.check(
            || format!("exists {:?} on {:?}", case.candidate, case.path),
            command_exists_on_path(&candidate, &host, &RealFiles),
            case.exists,
        );
    }

    for (index, case) in golden.launches.iter().enumerate() {
        replay_launch(index, case, &mut report);
    }
    report.finish("version_launcher");
}

// ─── Ports of launcher.test.ts ────────────────────────────────────────────────

#[test]
fn builds_launch_specs_for_enabled_providers() {
    let spec = build_provider_launch_spec(
        &with_command("claude", &["--resume"]),
        "C:\\Workspace",
        &darwin_host(),
    )
    .unwrap();
    assert_eq!(spec.executable, "claude");
    assert_eq!(spec.args, ["--resume"]);
    assert_eq!(spec.cwd, "C:\\Workspace");
}

#[test]
fn disabled_providers_fail_before_spawning() {
    let provider = ProviderConfig {
        id: ProviderId::Local,
        display_name: "Local".into(),
        backend_type: ProviderBackendType::LocalOpenaiCompatible,
        enabled: false,
        status_label: "Disabled".into(),
        launch_command: None,
        is_default: false,
        ..make_provider()
    };
    let result =
        build_provider_launch_spec(&provider, "C:\\Workspace", &darwin_host()).unwrap_err();
    assert_eq!(result.status(), "disabled");
    assert!(
        result
            .message()
            .to_lowercase()
            .contains("configure a command")
    );
}

#[test]
fn unsafe_configured_launch_commands_fail_before_spawning() {
    let result = build_provider_launch_spec(
        &with_command("codex & calc", &[]),
        "C:\\Workspace",
        &darwin_host(),
    )
    .unwrap_err();
    assert_eq!(result.status(), "spawn-error");
    assert!(
        result
            .message()
            .to_lowercase()
            .contains("unsafe launch command")
    );
}

const UNSAFE_EXECUTABLES: [&str; 6] = [
    "codex; echo hacked",
    "codex && echo hacked",
    "codex | echo hacked",
    "codex $(echo hacked)",
    "codex --dangerous-extra-arg",
    "codex.cmd & echo hacked",
];

#[test]
fn configured_launch_commands_reject_shell_injection_and_extra_arguments() {
    for executable in UNSAFE_EXECUTABLES {
        let result = build_provider_launch_spec(
            &with_command(executable, &[]),
            "C:\\Workspace",
            &darwin_host(),
        )
        .unwrap_err();
        assert_eq!(result.status(), "spawn-error", "{executable}");
    }
}

#[test]
fn command_exists_on_path_rejects_unsafe_executable_candidates_without_launching_a_shell() {
    for executable in UNSAFE_EXECUTABLES {
        assert!(
            !command_exists_on_path(executable, &darwin_host(), &RealFiles),
            "{executable}"
        );
    }
}

#[cfg(unix)]
#[test]
fn command_exists_on_path_accepts_a_normal_executable_path() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ubume-test-tool");
    std::fs::write(&path, "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(command_exists_on_path(
        &path.to_string_lossy(),
        &darwin_host(),
        &RealFiles
    ));
}

/// A file system given as a list of existing paths, for Windows lookups on any machine.
struct ListedFiles(Vec<&'static str>);

impl FileProbe for ListedFiles {
    fn exists(&self, path: &str) -> bool {
        self.0.contains(&path)
    }

    fn is_executable(&self, _path: &str) -> bool {
        panic!("Windows lookups only ask whether a file exists")
    }
}

#[test]
fn command_exists_on_path_follows_windows_path_and_extension_rules() {
    let host = |path_ext: Option<&str>| {
        let mut env = Env::from_pairs(Platform::Win32, [("Path", "C:\\Tools;;D:\\Bin")]);
        if let Some(path_ext) = path_ext {
            env.set("PATHEXT", path_ext);
        }
        Host::new(Platform::Win32, env, "C:\\Users\\me", "C:\\Work")
    };
    let files = ListedFiles(vec![
        "C:\\Tools\\codex.cmd",
        "D:\\Bin\\claude.exe",
        "D:\\Bin\\agy",
        "C:\\Work\\local\\vibe.exe",
    ]);
    assert!(command_exists_on_path("codex", &host(None), &files));
    assert!(command_exists_on_path("claude", &host(None), &files));
    assert!(command_exists_on_path("agy", &host(None), &files));
    assert!(command_exists_on_path("codex.cmd", &host(None), &files));
    assert!(!command_exists_on_path("codex.exe", &host(None), &files));
    assert!(!command_exists_on_path(
        "codex",
        &host(Some(".EXE")),
        &files
    ));
    assert!(command_exists_on_path(
        "claude",
        &host(Some(".EXE")),
        &files
    ));
    assert!(command_exists_on_path(
        "C:\\Tools\\codex.cmd",
        &host(None),
        &files
    ));
    assert!(command_exists_on_path(
        "local\\vibe.exe",
        &host(None),
        &files
    ));
    assert!(!command_exists_on_path(
        "C:\\Tools\\codex",
        &host(None),
        &files
    ));
}

/// Every spawn a fake saw: executable, arguments and folder.
type SpawnLog = Rc<RefCell<Vec<(String, Vec<String>, String)>>>;

fn spawned_with(
    record: SpawnLog,
    outcome: Result<CliExit, CliSpawnError>,
) -> impl Fn(&str, &[String], &str) -> Result<CliExit, CliSpawnError> {
    move |executable: &str, args: &[String], cwd: &str| {
        record
            .borrow_mut()
            .push((executable.to_string(), args.to_vec(), cwd.to_string()));
        outcome.clone()
    }
}

fn exit(code: i64) -> Result<CliExit, CliSpawnError> {
    Ok(CliExit {
        exit_code: Some(code),
        signal: None,
    })
}

fn spawn_failure(code: &str, message: &str) -> Result<CliExit, CliSpawnError> {
    Err(CliSpawnError {
        code: Some(code.into()),
        message: message.into(),
    })
}

struct Stdin {
    events: Rc<RefCell<Vec<String>>>,
}

impl RawModeStream for Stdin {
    fn is_raw(&self) -> bool {
        true
    }

    fn set_raw_mode(&mut self, enabled: bool) -> Result<(), String> {
        let event = if enabled { "raw-on" } else { "raw-off" };
        self.events.borrow_mut().push(event.into());
        Ok(())
    }
}

#[test]
fn missing_command_spawn_errors_become_friendly_launch_results() {
    let calls = Rc::default();
    let spawner = spawned_with(calls, spawn_failure("ENOENT", "not found"));
    let available = |_: &str| true;
    let result = launch_provider_cli(
        &make_provider(),
        "C:\\Workspace",
        LaunchCliOptions {
            spawn: Some(&spawner),
            command_exists: Some(&available),
            ..LaunchCliOptions::default()
        },
        &darwin_host(),
    );
    assert_eq!(result.status(), "missing-command");
    assert!(result.message().contains("`codex`") && result.message().contains("PATH"));
}

#[test]
fn missing_command_preflight_fails_before_suspending_raw_mode() {
    let events = Rc::new(RefCell::new(Vec::new()));
    let calls = Rc::new(RefCell::new(Vec::new()));
    let spawner = spawned_with(Rc::clone(&calls), exit(0));
    let mut stdin = Stdin {
        events: Rc::clone(&events),
    };
    let unavailable = |_: &str| false;
    let result = launch_provider_cli(
        &make_provider(),
        "C:\\Workspace",
        LaunchCliOptions {
            stdin: Some(&mut stdin),
            spawn: Some(&spawner),
            command_exists: Some(&unavailable),
            ..LaunchCliOptions::default()
        },
        &darwin_host(),
    );
    assert_eq!(result.status(), "missing-command");
    assert!(calls.borrow().is_empty());
    assert!(events.borrow().is_empty());
}

#[test]
fn launch_restores_raw_mode_after_child_exits() {
    let events = Rc::new(RefCell::new(Vec::new()));
    let spawner = spawned_with(Rc::default(), exit(0));
    let mut stdin = Stdin {
        events: Rc::clone(&events),
    };
    let available = |_: &str| true;
    let result = launch_provider_cli(
        &make_provider(),
        "C:\\Workspace",
        LaunchCliOptions {
            stdin: Some(&mut stdin),
            spawn: Some(&spawner),
            command_exists: Some(&available),
            ..LaunchCliOptions::default()
        },
        &darwin_host(),
    );
    assert_eq!(result.status(), "completed");
    assert_eq!(*events.borrow(), ["raw-off", "raw-on"]);
}

#[test]
fn launch_passes_the_workspace_root_as_the_child_cwd() {
    let calls = Rc::new(RefCell::new(Vec::new()));
    let spawner = spawned_with(Rc::clone(&calls), exit(0));
    let available = |_: &str| true;
    let result = launch_provider_cli(
        &make_provider(),
        "C:\\Workspace\\Project",
        LaunchCliOptions {
            spawn: Some(&spawner),
            command_exists: Some(&available),
            ..LaunchCliOptions::default()
        },
        &darwin_host(),
    );
    assert_eq!(result.status(), "completed");
    assert_eq!(calls.borrow()[0].2, "C:\\Workspace\\Project");
}

#[test]
fn launch_wraps_windows_batch_commands_without_enabling_shell_mode() {
    let calls = Rc::new(RefCell::new(Vec::new()));
    let spawner = spawned_with(Rc::clone(&calls), exit(0));
    let available = |_: &str| true;
    let host = Host::new(
        Platform::Win32,
        Env::new(Platform::Win32),
        "C:\\Users\\me",
        "C:\\Workspace",
    );
    let result = launch_provider_cli(
        &with_command("codex.cmd", &["--resume"]),
        "C:\\Workspace",
        LaunchCliOptions {
            spawn: Some(&spawner),
            command_exists: Some(&available),
            ..LaunchCliOptions::default()
        },
        &host,
    );
    assert_eq!(result.status(), "completed");
    let calls = calls.borrow();
    assert_eq!(calls[0].0, "cmd.exe");
    assert_eq!(
        calls[0].1,
        ["/d", "/s", "/c", "call", "codex.cmd", "--resume"]
    );
}

#[test]
fn launch_refuses_unsafe_windows_batch_arguments() {
    let calls = Rc::new(RefCell::new(Vec::new()));
    let spawner = spawned_with(Rc::clone(&calls), exit(0));
    let available = |_: &str| true;
    let host = Host::new(
        Platform::Win32,
        Env::new(Platform::Win32),
        "C:\\Users\\me",
        "C:\\Workspace",
    );
    let result = launch_provider_cli(
        &with_command("codex.cmd", &["a&b"]),
        "C:\\Workspace",
        LaunchCliOptions {
            spawn: Some(&spawner),
            command_exists: Some(&available),
            ..LaunchCliOptions::default()
        },
        &host,
    );
    assert_eq!(
        result,
        ProviderLaunchResult::SpawnError {
            error_code: None,
            message: "OpenAI could not be launched. Windows batch argument contains characters that are unsafe for cmd.exe batch launch.".into(),
        }
    );
    assert!(calls.borrow().is_empty());
}

fn hooked_launch(outcome: Result<CliExit, CliSpawnError>) -> (ProviderLaunchResult, Vec<String>) {
    let events = Rc::new(RefCell::new(Vec::new()));
    let spawn_events = Rc::clone(&events);
    let spawner = move |_: &str, _: &[String], _: &str| {
        spawn_events.borrow_mut().push("spawn".to_string());
        outcome.clone()
    };
    let mut stdin = Stdin {
        events: Rc::clone(&events),
    };
    let before_events = Rc::clone(&events);
    let mut before = move || before_events.borrow_mut().push("before".to_string());
    let after_events = Rc::clone(&events);
    let mut after = move || after_events.borrow_mut().push("after".to_string());
    let available = |_: &str| true;
    let result = launch_provider_cli(
        &make_provider(),
        "C:\\Workspace",
        LaunchCliOptions {
            stdin: Some(&mut stdin),
            before_launch: Some(&mut before),
            after_launch: Some(&mut after),
            spawn: Some(&spawner),
            command_exists: Some(&available),
            verify_agy: None,
        },
        &darwin_host(),
    );
    let events = events.borrow().clone();
    (result, events)
}

#[test]
fn launch_runs_suspend_and_resume_hooks_around_raw_mode_changes() {
    let (result, events) = hooked_launch(exit(0));
    assert_eq!(result.status(), "completed");
    assert_eq!(events, ["before", "raw-off", "spawn", "raw-on", "after"]);
}

#[test]
fn launch_restores_terminal_state_after_child_spawn_error() {
    let (result, events) = hooked_launch(spawn_failure("EPERM", "blocked"));
    assert_eq!(result.status(), "spawn-error");
    assert_eq!(events, ["before", "raw-off", "spawn", "raw-on", "after"]);
}

#[test]
fn launch_cli_command_hands_the_terminal_to_an_arbitrary_command_in_its_own_folder() {
    let events = Rc::new(RefCell::new(Vec::new()));
    let calls = Rc::new(RefCell::new(Vec::new()));
    let spawner = spawned_with(Rc::clone(&calls), exit(0));
    let mut stdin = Stdin {
        events: Rc::clone(&events),
    };
    let available = |_: &str| true;
    let result = launch_cli_command(
        "Claude Code",
        &ProviderLaunchSpec {
            executable: "claude".into(),
            args: vec!["--resume".into(), "abc-123".into()],
            cwd: "/work/app".into(),
        },
        LaunchCliOptions {
            stdin: Some(&mut stdin),
            spawn: Some(&spawner),
            command_exists: Some(&available),
            ..LaunchCliOptions::default()
        },
        &darwin_host(),
    );
    assert_eq!(result.status(), "completed");
    assert!(
        result
            .message()
            .starts_with("Claude Code launch finished with exit code 0")
    );
    assert_eq!(
        calls.borrow()[0],
        (
            "claude".to_string(),
            vec!["--resume".to_string(), "abc-123".to_string()],
            "/work/app".to_string()
        )
    );
    assert_eq!(*events.borrow(), ["raw-off", "raw-on"]);
}

#[test]
fn launch_cli_command_reports_a_missing_executable_without_touching_raw_mode() {
    let events = Rc::new(RefCell::new(Vec::new()));
    let mut stdin = Stdin {
        events: Rc::clone(&events),
    };
    let unavailable = |_: &str| false;
    let result = launch_cli_command(
        "Codex",
        &ProviderLaunchSpec {
            executable: "codex".into(),
            args: vec!["resume".into(), "x".into()],
            cwd: "/work".into(),
        },
        LaunchCliOptions {
            stdin: Some(&mut stdin),
            command_exists: Some(&unavailable),
            ..LaunchCliOptions::default()
        },
        &darwin_host(),
    );
    assert_eq!(result.status(), "missing-command");
    assert!(
        result
            .message()
            .starts_with("Codex could not be launched because `codex`")
    );
    assert!(events.borrow().is_empty());
}

#[test]
fn a_google_command_must_be_the_antigravity_cli() {
    let provider = ProviderConfig {
        id: ProviderId::Google,
        display_name: "Google".into(),
        ..with_command("agy", &[])
    };
    let refused = |executable: &str, cwd: &str| -> Result<(), String> {
        assert_eq!((executable, cwd), ("agy", "/work"));
        Err("The configured Google executable does not expose the Antigravity CLI interface. Configure agy, not Gemini CLI.".into())
    };
    let spawner = spawned_with(Rc::default(), exit(0));
    let available = |_: &str| true;
    let result = launch_provider_cli(
        &provider,
        "/work",
        LaunchCliOptions {
            spawn: Some(&spawner),
            command_exists: Some(&available),
            verify_agy: Some(&refused),
            ..LaunchCliOptions::default()
        },
        &darwin_host(),
    );
    assert_eq!(result.status(), "missing-command");
    assert!(result.message().contains("Antigravity"));

    let accepted = |_: &str, _: &str| Ok(());
    let result = launch_provider_cli(
        &provider,
        "/work",
        LaunchCliOptions {
            spawn: Some(&spawner),
            command_exists: Some(&available),
            verify_agy: Some(&accepted),
            ..LaunchCliOptions::default()
        },
        &darwin_host(),
    );
    assert_eq!(result.message(), "Google launch finished with exit code 0.");

    // The removed Gemini CLI is refused before anything is run.
    let gemini = ProviderConfig {
        id: ProviderId::Google,
        display_name: "Google".into(),
        ..with_command("gemini", &[])
    };
    let result = launch_provider_cli(
        &gemini,
        "/work",
        LaunchCliOptions {
            spawn: Some(&spawner),
            command_exists: Some(&available),
            ..LaunchCliOptions::default()
        },
        &darwin_host(),
    );
    assert_eq!(
        result,
        ProviderLaunchResult::MissingCommand {
            message: "Google requires Antigravity (agy), not the removed Gemini CLI.".into()
        }
    );
}

// ─── Real launches of a stand-in tool ─────────────────────────────────────────

#[cfg(unix)]
fn real_host(cwd: &Path) -> Host {
    Host::new(
        Platform::current(),
        Env::from_process(),
        "/nonexistent-home",
        &cwd.to_string_lossy(),
    )
}

#[cfg(unix)]
#[test]
fn a_real_tool_gets_the_terminal_its_arguments_and_folder_and_reports_its_exit() {
    let tool = FakeExecutable::new(
        "provider-tool",
        r#"log({ argv: process.argv.slice(2), cwd: process.cwd() });
if (scenario.signal) process.kill(process.pid, "SIGTERM");
else process.exit(scenario.code);"#,
        &json!({ "code": 3 }),
    );
    let work = tempfile::tempdir().unwrap();
    let work_path = work.path().canonicalize().unwrap();
    let host = real_host(&work_path);
    let spec = ProviderLaunchSpec {
        executable: tool.path().to_string_lossy().into_owned(),
        args: vec!["--resume".into(), "a b".into()],
        cwd: work_path.to_string_lossy().into_owned(),
    };
    let result = launch_cli_command("Stand-in", &spec, LaunchCliOptions::default(), &host);
    assert_eq!(
        result,
        ProviderLaunchResult::Completed {
            exit_code: Some(3),
            signal: None,
            message: "Stand-in launch finished with exit code 3.".into(),
        }
    );
    let log = tool.read_log();
    assert_eq!(log[0]["argv"], json!(["--resume", "a b"]));
    assert_eq!(log[0]["cwd"], json!(work_path.to_string_lossy()));

    let signalled = FakeExecutable::new(
        "provider-tool",
        r#"process.kill(process.pid, "SIGTERM"); setTimeout(() => {}, 5000);"#,
        &json!({}),
    );
    let spec = ProviderLaunchSpec {
        executable: signalled.path().to_string_lossy().into_owned(),
        ..spec
    };
    let result = launch_cli_command("Stand-in", &spec, LaunchCliOptions::default(), &host);
    assert_eq!(
        result,
        ProviderLaunchResult::Completed {
            exit_code: None,
            signal: Some("SIGTERM".into()),
            message: "Stand-in launch finished.".into(),
        }
    );
}

#[cfg(unix)]
#[test]
fn real_launch_failures_are_reported_as_the_reference_reports_them() {
    use std::os::unix::fs::PermissionsExt;
    let work = tempfile::tempdir().unwrap();
    let host = real_host(work.path());
    let available = |_: &str| true;
    let missing = work
        .path()
        .join("not-installed")
        .to_string_lossy()
        .into_owned();
    let result = launch_cli_command(
        "Stand-in",
        &ProviderLaunchSpec {
            executable: missing.clone(),
            args: Vec::new(),
            cwd: work.path().to_string_lossy().into_owned(),
        },
        LaunchCliOptions {
            command_exists: Some(&available),
            ..LaunchCliOptions::default()
        },
        &host,
    );
    assert_eq!(
        result,
        ProviderLaunchResult::MissingCommand {
            message: format!(
                "Stand-in could not be launched because `{missing}` is not installed or not available on PATH."
            ),
        }
    );

    let plain = work.path().join("plain-file");
    std::fs::write(&plain, "not a program").unwrap();
    std::fs::set_permissions(&plain, std::fs::Permissions::from_mode(0o644)).unwrap();
    let plain = plain.to_string_lossy().into_owned();
    let spec = ProviderLaunchSpec {
        executable: plain.clone(),
        args: Vec::new(),
        cwd: work.path().to_string_lossy().into_owned(),
    };
    // Without the override the preflight finds nothing to run.
    assert_eq!(
        launch_cli_command("Stand-in", &spec, LaunchCliOptions::default(), &host).status(),
        "missing-command"
    );
    let result = launch_cli_command(
        "Stand-in",
        &spec,
        LaunchCliOptions {
            command_exists: Some(&available),
            ..LaunchCliOptions::default()
        },
        &host,
    );
    assert_eq!(
        result,
        ProviderLaunchResult::SpawnError {
            error_code: Some("EACCES".into()),
            message: format!(
                "Stand-in could not be launched because permission was denied for `{plain}`."
            ),
        }
    );
}
