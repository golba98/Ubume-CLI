//! Replays `parity/core/version_package_manager.ts` and ports the cases of
//! `src/core/version/packageManager.test.ts`. Update commands go to fake runners; nothing
//! is installed.

use std::cell::Cell;

use serde::Deserialize;
use ubume_core::process::command_runner::{
    CommandResult, CommandSpec, CommandStatus, CommandStreamHandlers, ShellCommandOptions,
    child_environment,
};
use ubume_core::process::output_capture::OutputCapture;
use ubume_core::version::package_manager::*;
use ubume_core::{Env, Host, Platform};
use ubume_json::{Value, json};
use ubume_testkit::{Report, load_golden};

fn env_of(pairs: &[(&str, &str)]) -> Env {
    Env::from_pairs(Platform::Linux, pairs.iter().copied())
}

fn manager(id: &str) -> GlobalPackageManager {
    GlobalPackageManager::from_id(id).unwrap()
}

fn platform(id: &str) -> Platform {
    match id {
        "linux" => Platform::Linux,
        "darwin" => Platform::Darwin,
        "win32" => Platform::Win32,
        _ => Platform::Other,
    }
}

fn capture_value(capture: OutputCapture) -> Value {
    match capture {
        OutputCapture::Full => Value::Null,
        OutputCapture::Bounded { max_chars } => json!({ "maxChars": max_chars }),
    }
}

#[derive(Deserialize)]
struct Detection {
    via: String,
    path: String,
    pm: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CommandCase {
    pm: String,
    display_command: String,
    argv: Vec<String>,
    guidance: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PermissionCase {
    exit_code: Option<i64>,
    error_code: Option<String>,
    stderr: String,
    permission: bool,
}

#[derive(Deserialize)]
struct Routing {
    platform: String,
    pm: String,
    cwd: String,
    call: Value,
}

#[derive(Deserialize)]
struct Golden {
    detection: Vec<Detection>,
    commands: Vec<CommandCase>,
    permission: Vec<PermissionCase>,
    routing: Vec<Routing>,
}

/// What a child started with `env` on `platform` would see of the rule that the current
/// folder is never searched for programs.
fn no_default_cwd(env: Option<&Env>, platform: Platform) -> Value {
    let host = Host::new(platform, Env::new(platform), "", "/work");
    child_environment(env, &host)
        .get("NoDefaultCurrentDirectoryInExePath")
        .map_or(Value::Null, |value| json!(value))
}

fn route(pm: GlobalPackageManager, platform: Platform, cwd: &str) -> Value {
    run_update_command_with(
        pm,
        CommandStreamHandlers::default(),
        platform,
        cwd,
        |spec: CommandSpec, _| {
            Ok::<_, String>(json!({
                "kind": "argv",
                "spec": {
                    "executable": spec.executable,
                    "args": spec.args,
                    "cwd": spec.cwd,
                    "timeoutMs": spec.timeout_ms,
                    "capture": capture_value(spec.capture),
                    "noDefaultCwd": no_default_cwd(spec.env.as_ref(), platform),
                },
            }))
        },
        |command: &str, options: ShellCommandOptions, _| {
            Ok(json!({
                "kind": "shell",
                "command": command,
                "options": {
                    "cwd": options.cwd,
                    "timeoutMs": options.timeout_ms,
                    "capture": capture_value(options.capture),
                    "noDefaultCwd": no_default_cwd(options.env.as_ref(), platform),
                },
            }))
        },
    )
    .unwrap()
}

#[test]
fn package_managers_match_the_reference() {
    let golden: Golden = load_golden("core", "version_package_manager.json");
    let mut report = Report::default();
    for case in &golden.detection {
        let got = if case.via == "env" {
            detect_global_package_manager(&env_of(&[("UBUME_LAUNCHER_SCRIPT", &case.path)]), None)
        } else {
            detect_global_package_manager(
                &env_of(&[("UBUME_LAUNCHER_SCRIPT", "/x/.bun/y")]),
                Some(&case.path),
            )
        };
        report.check(
            || format!("detect {:?} via {}", case.path, case.via),
            got.id(),
            case.pm.as_str(),
        );
    }
    for case in &golden.commands {
        let pm = manager(&case.pm);
        let command = get_update_command(pm);
        report.check(
            || format!("{} display", case.pm),
            command.display_command,
            case.display_command.clone(),
        );
        report.check(
            || format!("{} argv", case.pm),
            command.argv.to_vec(),
            case.argv.iter().map(String::as_str).collect(),
        );
        report.check(
            || format!("{} guidance", case.pm),
            format_permission_guidance(pm),
            case.guidance.clone(),
        );
    }
    for case in &golden.permission {
        let result = CommandResult {
            status: if case.exit_code == Some(0) {
                CommandStatus::Completed
            } else {
                CommandStatus::Failed
            },
            exit_code: case.exit_code,
            stdout: "EACCES on stdout".into(),
            stderr: case.stderr.clone(),
            error_code: case.error_code.clone(),
            user_message: "x".into(),
            ..CommandResult::completed()
        };
        report.check(
            || {
                format!(
                    "permission of {:?} {:?} {:?}",
                    case.exit_code, case.error_code, case.stderr
                )
            },
            is_permission_error(&result),
            case.permission,
        );
    }
    for case in &golden.routing {
        report.check(
            || format!("route {} on {} in {:?}", case.pm, case.platform, case.cwd),
            ubume_json::stringify(&route(
                manager(&case.pm),
                platform(&case.platform),
                &case.cwd,
            )),
            ubume_json::stringify(&case.call),
        );
    }
    report.finish("version_package_manager");
}

// ─── Ports of packageManager.test.ts ──────────────────────────────────────────

#[test]
fn detect_global_package_manager_detects_each_layout() {
    let cases = [
        ("/usr/local/lib/node_modules/ubume/bin/ubume.js", "npm"),
        (
            "C:\\Users\\Example\\AppData\\Roaming\\npm\\node_modules\\ubume\\bin\\ubume.js",
            "npm",
        ),
        (
            "/home/user/.local/share/pnpm/global/5/node_modules/ubume/bin/ubume.js",
            "pnpm",
        ),
        (
            "C:\\Users\\Example\\AppData\\Local\\pnpm\\global\\5\\node_modules\\ubume\\bin\\ubume.js",
            "pnpm",
        ),
        (
            "/home/user/.bun/install/global/node_modules/ubume/bin/ubume.js",
            "bun",
        ),
        (
            "C:\\Users\\Example\\.bun\\install\\global\\node_modules\\ubume\\bin\\ubume.js",
            "bun",
        ),
        (
            "/home/user/.config/yarn/global/node_modules/ubume/bin/ubume.js",
            "yarn",
        ),
        (
            "C:\\Users\\Example\\AppData\\Local\\Yarn\\config\\global\\node_modules\\ubume\\bin\\ubume.js",
            "yarn",
        ),
    ];
    for (path, expected) in cases {
        assert_eq!(
            detect_global_package_manager(&env_of(&[("UBUME_LAUNCHER_SCRIPT", path)]), None).id(),
            expected,
            "{path}"
        );
    }
}

#[test]
fn detect_global_package_manager_reads_a_windows_environment_without_regard_to_case() {
    let env = Env::from_pairs(
        Platform::Win32,
        [(
            "ubume_launcher_script",
            "C:\\Users\\Example\\.bun\\bin\\ubume.exe",
        )],
    );
    assert_eq!(
        detect_global_package_manager(&env, None),
        GlobalPackageManager::Bun
    );
}

#[test]
fn detect_global_package_manager_defaults_to_npm_when_no_launcher_path_is_available() {
    assert_eq!(
        detect_global_package_manager(&env_of(&[]), Some("")),
        GlobalPackageManager::Npm
    );
    assert_eq!(
        detect_global_package_manager(&env_of(&[]), None),
        GlobalPackageManager::Npm
    );
}

#[test]
fn detect_global_package_manager_prefers_the_explicit_override_over_the_environment() {
    let pm = detect_global_package_manager(
        &env_of(&[(
            "UBUME_LAUNCHER_SCRIPT",
            "/usr/local/lib/node_modules/ubume/bin/ubume.js",
        )]),
        Some("/home/user/.bun/install/global/node_modules/ubume/bin/ubume.js"),
    );
    assert_eq!(pm, GlobalPackageManager::Bun);
}

#[test]
fn get_update_command_returns_the_right_command_per_package_manager() {
    assert_eq!(
        get_update_command(GlobalPackageManager::Npm).display_command,
        "npm install -g ubume@latest --prefer-online --legacy-peer-deps"
    );
    assert_eq!(
        get_update_command(GlobalPackageManager::Pnpm).display_command,
        "pnpm add -g ubume@latest"
    );
    assert_eq!(
        get_update_command(GlobalPackageManager::Yarn).display_command,
        "yarn global add ubume@latest"
    );
    assert_eq!(
        get_update_command(GlobalPackageManager::Bun).display_command,
        "bun add -g ubume@latest"
    );
}

#[test]
fn get_update_command_argv_matches_its_display_command() {
    for pm in GlobalPackageManager::ALL {
        let command = get_update_command(*pm);
        assert_eq!(command.argv.join(" "), command.display_command);
    }
}

fn failed_result(exit_code: Option<i64>, error_code: Option<&str>, stderr: &str) -> CommandResult {
    CommandResult {
        status: if exit_code.is_none() {
            CommandStatus::SpawnError
        } else {
            CommandStatus::Failed
        },
        exit_code,
        stderr: stderr.into(),
        error_code: error_code.map(str::to_string),
        ..CommandResult::completed()
    }
}

#[test]
fn is_permission_error_detects_eacces_and_eperm_spawn_error_codes() {
    assert!(is_permission_error(&failed_result(
        None,
        Some("EACCES"),
        ""
    )));
    assert!(is_permission_error(&failed_result(None, Some("EPERM"), "")));
    assert!(!is_permission_error(&failed_result(
        None,
        Some("ENOENT"),
        ""
    )));
}

#[test]
fn is_permission_error_detects_npm_eacces_reported_via_stderr_with_nonzero_exit() {
    let result = failed_result(
        Some(243),
        None,
        "npm ERR! Error: EACCES: permission denied, access '/usr/local/lib/node_modules'",
    );
    assert!(is_permission_error(&result));
}

#[test]
fn is_permission_error_is_false_for_ordinary_failures() {
    assert!(!is_permission_error(&failed_result(
        Some(1),
        None,
        "npm ERR! network timeout"
    )));
}

#[test]
fn format_permission_guidance_never_suggests_sudo_and_shows_the_update_command() {
    for pm in GlobalPackageManager::ALL {
        let guidance = format_permission_guidance(*pm);
        assert!(!guidance.to_lowercase().contains("sudo"));
        assert!(guidance.contains(get_update_command(*pm).argv[0]));
    }
}

#[test]
fn format_permission_guidance_for_npm_mentions_npm_config_get_prefix() {
    assert!(
        format_permission_guidance(GlobalPackageManager::Npm).contains("npm config get prefix")
    );
}

#[test]
fn run_update_command_uses_argv_spawn_on_posix() {
    let mut calls = Vec::new();
    let outcome = run_update_command_with(
        GlobalPackageManager::Npm,
        CommandStreamHandlers::default(),
        Platform::Linux,
        "/work",
        |spec, _| {
            calls.push(spec);
            Ok(CommandResult::completed())
        },
        |_, _, _| panic!("shell path must not be used on POSIX"),
    )
    .unwrap();
    assert_eq!(outcome.status, CommandStatus::Completed);
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].executable, "npm");
    assert_eq!(
        calls[0].args,
        [
            "install",
            "-g",
            "ubume@latest",
            "--prefer-online",
            "--legacy-peer-deps"
        ]
    );
    assert_eq!(calls[0].timeout_ms, Some(300_000.0));
    assert_eq!(calls[0].cwd, "/work");
}

#[test]
fn run_update_command_routes_through_the_shell_on_windows_for_cmd_shim_support() {
    let mut shell_calls = Vec::new();
    run_update_command_with(
        GlobalPackageManager::Pnpm,
        CommandStreamHandlers::default(),
        Platform::Win32,
        "C:\\Work",
        |_, _| -> Result<CommandResult, String> { panic!("argv path must not be used on win32") },
        |command, _, _| {
            shell_calls.push(command.to_string());
            Ok(CommandResult::completed())
        },
    )
    .unwrap();
    assert_eq!(shell_calls, ["pnpm add -g ubume@latest"]);
}

struct FakeRun {
    canceled: Cell<bool>,
}

impl FakeRun {
    fn cancel(&self) {
        self.canceled.set(true);
    }
}

#[test]
fn run_update_command_exposes_cancel_from_the_underlying_runner() {
    let run = run_update_command_with(
        GlobalPackageManager::Npm,
        CommandStreamHandlers::default(),
        Platform::Linux,
        "/work",
        |_, _| {
            Ok(FakeRun {
                canceled: Cell::new(false),
            })
        },
        |_, _, _| unreachable!(),
    )
    .unwrap();
    run.cancel();
    assert!(run.canceled.get());
}

#[test]
fn a_runner_refusal_is_returned_to_the_caller() {
    let refused = run_update_command_with(
        GlobalPackageManager::Bun,
        CommandStreamHandlers::default(),
        Platform::Darwin,
        "/work",
        |_, _| -> Result<(), String> { Err("Command executable is empty.".into()) },
        |_, _, _| unreachable!(),
    );
    assert_eq!(refused, Err("Command executable is empty.".to_string()));
}

/// The update runs from a private folder of its own, never from the folder the user is in, and
/// that folder is gone once the process has ended.
#[cfg(unix)]
#[test]
fn run_update_command_runs_from_a_private_temporary_folder_and_removes_it() {
    let sandbox = ubume_testkit::IsolatedEnv::new();
    let bin = sandbox.root().join("fakebin");
    let temp = sandbox.root().join("tmp");
    let project = sandbox.project();
    let log = sandbox.root().join("cwd.log");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::create_dir_all(&temp).unwrap();
    let npm = bin.join("npm");
    std::fs::write(
        &npm,
        format!(
            "#!/bin/sh\npwd -P > '{}'\nls -ld . >> '{}'\n",
            log.display(),
            log.display()
        ),
    )
    .unwrap();
    ubume_testkit::make_executable(&npm);
    let env = Env::from_pairs(
        Platform::Linux,
        [
            ("PATH", format!("{}:/usr/bin:/bin", bin.display())),
            ("TMPDIR", temp.display().to_string()),
        ],
    );
    let host = Host::new(
        Platform::Linux,
        env,
        "/home/u",
        &project.display().to_string(),
    );

    let running = run_update_command(
        GlobalPackageManager::Npm,
        CommandStreamHandlers::default(),
        &host,
    )
    .unwrap();
    let result = running.wait();
    running.stopped().wait();
    assert_eq!(result.status, CommandStatus::Completed, "{result:?}");

    let written = std::fs::read_to_string(&log).unwrap();
    let mut lines = written.lines();
    let ran_in = lines.next().unwrap();
    let temp_real = temp.canonicalize().unwrap();
    assert!(
        ran_in.starts_with(&format!("{}/ubume-update-", temp_real.display())),
        "{ran_in}"
    );
    assert_ne!(
        std::path::Path::new(ran_in),
        project.canonicalize().unwrap()
    );
    assert!(lines.next().unwrap().starts_with("drwx------"), "{written}");
    // The folder is removed once the process has ended.
    let mut gone = false;
    for _ in 0..100 {
        if !std::path::Path::new(ran_in).exists() {
            gone = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(gone, "{ran_in} still exists");
}

#[test]
fn windows_updates_never_search_the_current_folder_for_programs() {
    for platform in [Platform::Win32, Platform::Linux] {
        let flag = no_default_cwd(None, platform);
        assert_eq!(
            flag,
            if platform.is_windows() {
                json!("1")
            } else {
                Value::Null
            }
        );
    }
    // An explicit environment is kept whole, with the flag added on Windows only.
    let given = Env::from_pairs(Platform::Win32, [("PATH", "C:\\x")]);
    let host = Host::new(Platform::Win32, Env::new(Platform::Win32), "", "C:\\w");
    let child = child_environment(Some(&given), &host);
    assert_eq!(child.get("PATH"), Some("C:\\x"));
    assert_eq!(child.get("NoDefaultCurrentDirectoryInExePath"), Some("1"));
}
