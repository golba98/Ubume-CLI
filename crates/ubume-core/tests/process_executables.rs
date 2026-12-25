//! Ports `core/executables/{executableResolver,codexExecutable,antigravityExecutable}.test.ts`.
//! Lookups are pure functions of a [`Host`] and a file probe, so both platforms run here
//! whatever the machine; the reference skips its Windows cases elsewhere. Command lookups
//! go to a fake runner, never to a real tool.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard};

use ubume_core::executables::codex_executable::{
    CodexSpawnOptions, reset_codex_executable_cache_for_tests, resolve_codex_executable,
    spawn_codex_process,
};
use ubume_core::executables::executable_resolver::{
    AgyResolveOptions, CachedExecutableOptions, ExecutableResolverOptions, build_spawn_spec,
    build_spawn_spec_with, find_executable, reset_agy_executable_cache_for_tests,
    resolve_agy_executable, resolve_executable,
};
use ubume_core::process::command_runner::{CommandResult, CommandSpec, CommandStatus};
use ubume_core::process::process_validation::FileProbe;
use ubume_core::terminal::external_editor::temp_dir;
use ubume_core::{Env, Host, Platform};

/// The resolver caches are process-wide; tests that use them take turns.
static CACHE_LOCK: Mutex<()> = Mutex::new(());

fn serial() -> MutexGuard<'static, ()> {
    let guard = CACHE_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    reset_codex_executable_cache_for_tests();
    reset_agy_executable_cache_for_tests();
    guard
}

/// Files that exist, each marked executable or not.
#[derive(Default)]
struct FakeFiles(BTreeMap<String, bool>);

impl FakeFiles {
    fn with(paths: &[&str]) -> FakeFiles {
        FakeFiles(paths.iter().map(|path| (path.to_string(), true)).collect())
    }
}

impl FileProbe for FakeFiles {
    fn exists(&self, path: &str) -> bool {
        self.0.contains_key(path)
    }

    fn is_executable(&self, path: &str) -> bool {
        self.0.get(path).copied().unwrap_or(false)
    }
}

const NODE: &str = "/opt/node/bin/node";

fn host(platform: Platform, pairs: &[(&str, &str)]) -> Host {
    let cwd = if platform.is_windows() {
        "C:\\work"
    } else {
        "/work"
    };
    Host::new(
        platform,
        Env::from_pairs(platform, pairs.iter().copied()),
        "/home/u",
        cwd,
    )
}

fn posix(pairs: &[(&str, &str)]) -> Host {
    host(Platform::Linux, pairs)
}

fn command_result(status: CommandStatus, exit_code: i64, stdout: &str) -> CommandResult {
    CommandResult {
        status,
        exit_code: Some(exit_code),
        stdout: stdout.to_string(),
        user_message: "Command completed.".to_string(),
        ..CommandResult::completed()
    }
}

fn failed() -> CommandResult {
    command_result(CommandStatus::Failed, 1, "")
}

fn rejects_as_unsafe(error: &str) {
    let lower = error.to_lowercase();
    assert!(
        lower.contains("shell metacharacters") || lower.contains("single executable name"),
        "{error}"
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

fn generic(label: &str) -> ExecutableResolverOptions<'static> {
    ExecutableResolverOptions {
        command_names: vec!["test".to_string()],
        label: label.to_string(),
        ..ExecutableResolverOptions::default()
    }
}

// ─── executableResolver.test.ts ─────────────────────────────────────────────────

#[test]
fn resolver_uses_configured_path() {
    let options = ExecutableResolverOptions {
        configured_path: Some(NODE.to_string()),
        ..generic("test")
    };
    assert_eq!(
        resolve_executable(&options, &posix(&[]), &FakeFiles::with(&[NODE])).unwrap(),
        NODE
    );
}

#[test]
fn resolver_uses_environment_override() {
    let options = ExecutableResolverOptions {
        env_overrides: vec!["TEST_EXECUTABLE".to_string()],
        ..generic("test")
    };
    let host = posix(&[("TEST_EXECUTABLE", "custom-test")]);
    assert_eq!(
        resolve_executable(&options, &host, &FakeFiles::default()).unwrap(),
        "custom-test"
    );
}

#[test]
fn resolver_rejects_environment_override_with_shell_metacharacters() {
    let options = ExecutableResolverOptions {
        env_overrides: vec!["TEST_EXECUTABLE".to_string()],
        ..generic("test")
    };
    let host = posix(&[("TEST_EXECUTABLE", "custom-test & calc")]);
    rejects_as_unsafe(&resolve_executable(&options, &host, &FakeFiles::default()).unwrap_err());
}

#[test]
fn resolver_rejects_malicious_environment_executable_candidates() {
    let options = ExecutableResolverOptions {
        env_overrides: vec!["TEST_EXECUTABLE".to_string()],
        ..generic("test")
    };
    for executable in UNSAFE_EXECUTABLES {
        for platform in [Platform::Linux, Platform::Win32] {
            let host = host(platform, &[("TEST_EXECUTABLE", executable)]);
            rejects_as_unsafe(
                &resolve_executable(&options, &host, &FakeFiles::default()).unwrap_err(),
            );
        }
    }
}

#[test]
fn resolver_rejects_configured_executable_values_that_include_arguments() {
    let options = ExecutableResolverOptions {
        configured_path: Some("test --version".to_string()),
        ..generic("test")
    };
    let error = resolve_executable(&options, &posix(&[]), &FakeFiles::default()).unwrap_err();
    assert!(
        error.to_lowercase().contains("single executable name"),
        "{error}"
    );
}

#[test]
fn resolver_accepts_quoted_executable_paths_with_spaces() {
    let path = "/tmp/ubume resolver 1/tool with spaces.exe";
    let options = ExecutableResolverOptions {
        configured_path: Some(format!("\"{path}\"")),
        ..generic("test")
    };
    let files = FakeFiles(BTreeMap::from([(path.to_string(), false)]));
    assert_eq!(
        resolve_executable(&options, &posix(&[]), &files).unwrap(),
        path
    );
}

#[test]
fn resolver_falls_back_to_bare_name_if_not_found() {
    let run = |_: CommandSpec| Ok(failed());
    let options = ExecutableResolverOptions {
        run_command: Some(&run),
        command_names: vec!["mytest".to_string()],
        ..generic("test")
    };
    for platform in [Platform::Linux, Platform::Win32] {
        assert_eq!(
            resolve_executable(&options, &host(platform, &[]), &FakeFiles::default()).unwrap(),
            "mytest"
        );
    }
}

#[test]
fn resolver_ignores_unsafe_where_exe_output() {
    let run = |_: CommandSpec| {
        Ok(command_result(
            CommandStatus::Completed,
            0,
            "codex.cmd & echo hacked\n",
        ))
    };
    let options = ExecutableResolverOptions {
        run_command: Some(&run),
        ..generic("test")
    };
    for platform in [Platform::Linux, Platform::Win32] {
        assert_eq!(
            resolve_executable(&options, &host(platform, &[]), &FakeFiles::default()).unwrap(),
            "test"
        );
    }
}

fn args(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| value.to_string()).collect()
}

#[test]
fn build_spawn_spec_rejects_unsafe_executable_candidates() {
    for executable in UNSAFE_EXECUTABLES {
        for platform in [Platform::Linux, Platform::Win32] {
            rejects_as_unsafe(
                &build_spawn_spec(executable, &[], platform, &host(platform, &[])).unwrap_err(),
            );
        }
    }
}

#[test]
fn build_spawn_spec_wraps_cmd_files_in_cmd_exe_on_windows() {
    let host = host(Platform::Win32, &[]);
    let spec = build_spawn_spec("test.cmd", &args(&["arg1"]), Platform::Win32, &host).unwrap();
    assert_eq!(spec.executable, "cmd.exe");
    assert_eq!(
        spec.args,
        args(&["/d", "/s", "/c", "call", "test.cmd", "arg1"])
    );
}

#[test]
fn build_spawn_spec_wraps_bat_files_in_cmd_exe_on_windows() {
    let host = host(Platform::Win32, &[]);
    let spec = build_spawn_spec("test.bat", &args(&["arg1"]), Platform::Win32, &host).unwrap();
    assert_eq!(spec.executable, "cmd.exe");
    assert_eq!(
        spec.args,
        args(&["/d", "/s", "/c", "call", "test.bat", "arg1"])
    );
}

#[test]
fn build_spawn_spec_does_not_wrap_exe_files_on_windows() {
    let host = host(Platform::Win32, &[]);
    let spec = build_spawn_spec("test.exe", &args(&["arg1"]), Platform::Win32, &host).unwrap();
    assert_eq!(spec.executable, "test.exe");
    assert_eq!(spec.args, args(&["arg1"]));
}

#[test]
fn build_spawn_spec_passes_cmd_through_unwrapped_on_non_windows() {
    let host = posix(&[]);
    let spec = build_spawn_spec("test.cmd", &args(&["arg1"]), Platform::Linux, &host).unwrap();
    assert_eq!(spec.executable, "test.cmd");
    assert_eq!(spec.args, args(&["arg1"]));
}

#[test]
fn build_spawn_spec_rejects_a_cmd_path_containing_a_batch_metacharacter_on_windows() {
    let host = host(Platform::Win32, &[]);
    let error =
        build_spawn_spec("./bad%name.cmd", &args(&["arg1"]), Platform::Win32, &host).unwrap_err();
    assert!(
        error
            .to_lowercase()
            .contains("unsafe for cmd.exe batch launch"),
        "{error}"
    );
}

#[test]
fn build_spawn_spec_rejects_batch_arguments_containing_cmd_metacharacters() {
    let host = host(Platform::Win32, &[]);
    let error = build_spawn_spec(
        "test.cmd",
        &args(&["safe", "& whoami"]),
        Platform::Win32,
        &host,
    )
    .unwrap_err();
    assert!(
        error
            .to_lowercase()
            .contains("unsafe for cmd.exe batch launch"),
        "{error}"
    );
}

#[test]
fn build_spawn_spec_rejects_every_unsafe_batch_argument_but_allows_parentheses() {
    let host = host(Platform::Win32, &[]);
    for unsafe_argument in [
        "a\nb",
        "a\rb",
        "a\0b",
        "say \"hi\"",
        ";calc",
        "<in",
        ">out",
        "`id`",
        "$HOME",
        "^err",
        "%PATH%",
        "!VAR!",
    ] {
        let error = build_spawn_spec(
            "test.cmd",
            &args(&[unsafe_argument]),
            Platform::Win32,
            &host,
        )
        .unwrap_err();
        assert!(
            error
                .to_lowercase()
                .contains("unsafe for cmd.exe batch launch"),
            "{unsafe_argument:?}: {error}"
        );
    }
    // Parentheses in standard Windows paths and Antigravity model selectors remain allowed.
    let spec = build_spawn_spec(
        "C:\\Program Files (x86)\\tool.cmd",
        &args(&["--model", "Gemini 3.5 Flash (High)"]),
        Platform::Win32,
        &host,
    )
    .unwrap();
    assert!(spec.args.contains(&"Gemini 3.5 Flash (High)".to_string()));
}

#[test]
fn windows_batch_files_start_through_the_system_cmd_exe_by_full_path() {
    let files = FakeFiles::with(&["C:\\Windows\\System32\\cmd.exe", "D:\\custom\\cmd.exe"]);
    let spawn = |host: &Host| {
        build_spawn_spec_with("tool.cmd", &args(&["a"]), Platform::Win32, host, &files)
            .unwrap()
            .executable
    };
    // No ComSpec and no SystemRoot: the default Windows folder.
    assert_eq!(
        spawn(&host(Platform::Win32, &[])),
        "C:\\Windows\\System32\\cmd.exe"
    );
    // ComSpec wins when it exists, and is trimmed.
    assert_eq!(
        spawn(&host(
            Platform::Win32,
            &[("ComSpec", " D:\\custom\\cmd.exe ")]
        )),
        "D:\\custom\\cmd.exe"
    );
    // A ComSpec that does not exist is ignored.
    assert_eq!(
        spawn(&host(Platform::Win32, &[("ComSpec", "E:\\gone\\cmd.exe")])),
        "C:\\Windows\\System32\\cmd.exe"
    );
    // A SystemRoot without the program leaves the bare name rather than the current folder.
    assert_eq!(
        spawn(&host(Platform::Win32, &[("SystemRoot", "E:\\Other")])),
        "cmd.exe"
    );
    // Only Windows hosts look; elsewhere the name is left as it is.
    assert_eq!(
        spawn(&host(
            Platform::Linux,
            &[("ComSpec", "D:\\custom\\cmd.exe")]
        )),
        "cmd.exe"
    );
}

#[test]
fn the_neutral_folder_follows_nodes_tmpdir_rules() {
    let tmp = |platform, pairs: &[(&str, &str)]| temp_dir(&host(platform, pairs));
    assert_eq!(tmp(Platform::Linux, &[]), "/tmp");
    assert_eq!(tmp(Platform::Linux, &[("TMPDIR", "/var/tmp/")]), "/var/tmp");
    assert_eq!(tmp(Platform::Linux, &[("TMPDIR", ""), ("TMP", "/t")]), "/t");
    assert_eq!(tmp(Platform::Linux, &[("TMPDIR", "/")]), "/");
    assert_eq!(tmp(Platform::Win32, &[("TEMP", "C:\\Temp\\")]), "C:\\Temp");
    assert_eq!(tmp(Platform::Win32, &[("TEMP", "C:\\")]), "C:\\");
    assert_eq!(
        tmp(Platform::Win32, &[("SystemRoot", "C:\\Windows")]),
        "C:\\Windows\\temp"
    );
}

#[test]
fn where_lookups_run_from_the_neutral_folder_and_search_only_path() {
    let host = host(Platform::Win32, &[("TEMP", "C:\\Temp")]);
    let files = FakeFiles::default();
    let seen: Mutex<Vec<CommandSpec>> = Mutex::new(Vec::new());
    let run = |spec: CommandSpec| {
        seen.lock().unwrap().push(spec);
        Ok(command_result(CommandStatus::Failed, 1, ""))
    };
    for name in ["codex", "C:\\x\\codex.exe", "bin/codex"] {
        let _ = resolve_executable(
            &ExecutableResolverOptions {
                run_command: Some(&run),
                command_names: vec![name.to_string()],
                label: "t".to_string(),
                ..ExecutableResolverOptions::default()
            },
            &host,
            &files,
        );
    }
    let seen = seen.lock().unwrap();
    let queries: Vec<&str> = seen.iter().map(|spec| spec.args[0].as_str()).collect();
    assert_eq!(queries, ["$PATH:codex", "C:\\x\\codex.exe", "bin/codex"]);
    for spec in seen.iter() {
        assert_eq!(spec.cwd, "C:\\Temp");
        assert_eq!(spec.executable, "where.exe");
        assert_eq!(
            spec.env
                .as_ref()
                .and_then(|env| env.get("NoDefaultCurrentDirectoryInExePath")),
            Some("1")
        );
    }
}

#[test]
fn path_search_skips_empty_and_current_folder_entries_and_folders() {
    let host = posix(&[("PATH", ":.:/opt/tools::/bin")]);
    let files = FakeFiles::with(&["codex", "./codex", "/opt/tools/codex"]);
    assert_eq!(
        find_executable("codex", "/work", &host, &files).as_deref(),
        Some("/opt/tools/codex")
    );
    // Without a match in a real folder nothing is found, though `./codex` and `codex` exist.
    let only_relative = FakeFiles::with(&["codex", "./codex"]);
    assert_eq!(
        find_executable("codex", "/work", &host, &only_relative),
        None
    );
}

// ─── codexExecutable.test.ts ────────────────────────────────────────────────────

/// A runner that counts its calls and answers with `result`.
struct CountingRunner {
    calls: AtomicUsize,
    executables: Mutex<Vec<String>>,
    result: CommandResult,
}

impl CountingRunner {
    fn new(result: CommandResult) -> CountingRunner {
        CountingRunner {
            calls: AtomicUsize::new(0),
            executables: Mutex::new(Vec::new()),
            result,
        }
    }

    fn run(&self, spec: CommandSpec) -> Result<CommandResult, String> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.executables.lock().unwrap().push(spec.executable);
        Ok(self.result.clone())
    }

    fn count(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

fn codex(
    run: Option<&(dyn Fn(CommandSpec) -> Result<CommandResult, String> + Sync)>,
    cwd: Option<&str>,
    configured_path: Option<&str>,
    host: &Host,
    files: &FakeFiles,
) -> Result<String, String> {
    resolve_codex_executable(
        CachedExecutableOptions {
            run_command: run,
            cwd,
            configured_path,
        },
        host,
        files,
    )
}

#[test]
fn codex_resolver_configured_path_wins_and_bypasses_env_and_path() {
    let _serial = serial();
    let runner = CountingRunner::new(CommandResult::completed());
    let run = |spec: CommandSpec| runner.run(spec);
    let host = posix(&[("CODEX_EXECUTABLE", "env-codex.cmd")]);
    let resolved = codex(
        Some(&run),
        None,
        Some(NODE),
        &host,
        &FakeFiles::with(&[NODE]),
    );
    assert_eq!(resolved.unwrap(), NODE);
    assert_eq!(
        runner.count(),
        0,
        "where.exe should not be called when configuredPath is set"
    );
}

#[test]
fn codex_resolver_codex_executable_env_var_used_when_no_configured_path() {
    let _serial = serial();
    let runner = CountingRunner::new(CommandResult::completed());
    let run = |spec: CommandSpec| runner.run(spec);
    let host = posix(&[("CODEX_EXECUTABLE", "env-codex.cmd")]);
    let resolved = codex(Some(&run), None, None, &host, &FakeFiles::default());
    assert_eq!(resolved.unwrap(), "env-codex.cmd");
    assert_eq!(
        runner.count(),
        0,
        "where.exe should not be called when CODEX_EXECUTABLE is set"
    );
}

#[test]
fn codex_resolver_rejects_unsafe_codex_executable_values() {
    let _serial = serial();
    let run = |_: CommandSpec| Ok(CommandResult::completed());
    let host = posix(&[("CODEX_EXECUTABLE", "codex.cmd & calc")]);
    rejects_as_unsafe(&codex(Some(&run), None, None, &host, &FakeFiles::default()).unwrap_err());
}

#[test]
fn codex_resolver_rejects_malicious_codex_executable_candidates() {
    let _serial = serial();
    let run = |_: CommandSpec| Ok(CommandResult::completed());
    for executable in UNSAFE_EXECUTABLES {
        reset_codex_executable_cache_for_tests();
        let host = posix(&[("CODEX_EXECUTABLE", executable)]);
        rejects_as_unsafe(
            &codex(Some(&run), None, None, &host, &FakeFiles::default()).unwrap_err(),
        );
    }
}

#[test]
fn codex_resolver_accepts_environment_executable_paths_with_spaces() {
    let _serial = serial();
    let path = "/tmp/ubume codex resolver 1/codex cli.exe";
    let run = |_: CommandSpec| Ok(CommandResult::completed());
    let quoted = format!("\"{path}\"");
    let host = posix(&[("CODEX_EXECUTABLE", quoted.as_str())]);
    let files = FakeFiles(BTreeMap::from([(path.to_string(), false)]));
    assert_eq!(codex(Some(&run), None, None, &host, &files).unwrap(), path);
}

#[test]
fn codex_resolver_windows_where_exe_path_lookup_used_when_no_env_or_config() {
    let _serial = serial();
    let resolved_path = "C:\\Temp\\codex.cmd";
    let runner = CountingRunner::new(command_result(
        CommandStatus::Completed,
        0,
        &format!("{resolved_path}\n"),
    ));
    let run = |spec: CommandSpec| runner.run(spec);
    let host = host(Platform::Win32, &[]);
    let resolved = codex(
        Some(&run),
        None,
        None,
        &host,
        &FakeFiles::with(&[resolved_path]),
    );
    assert_eq!(resolved.unwrap(), resolved_path);
    assert!(
        runner
            .executables
            .lock()
            .unwrap()
            .iter()
            .any(|executable| executable == "where.exe"),
        "where.exe should have been called"
    );
}

#[test]
fn codex_resolver_bare_fallback_returned_when_nothing_found_non_windows() {
    let _serial = serial();
    let run = |_: CommandSpec| Ok(failed());
    let resolved = codex(Some(&run), None, None, &posix(&[]), &FakeFiles::default());
    assert_eq!(
        resolved.unwrap(),
        "codex",
        "Should fall back to bare codex name"
    );
}

#[test]
fn codex_resolver_windows_bare_fallback_when_where_exe_fails() {
    let _serial = serial();
    let run = |_: CommandSpec| Ok(failed());
    let host = host(Platform::Win32, &[]);
    let resolved = codex(Some(&run), None, None, &host, &FakeFiles::default()).unwrap();
    assert!(
        ["codex.cmd", "codex.exe", "codex"].contains(&resolved.as_str()),
        "Unexpected fallback: {resolved}"
    );
}

#[test]
fn codex_resolver_cache_is_populated_after_first_resolution() {
    let _serial = serial();
    let host = posix(&[("CODEX_EXECUTABLE", "env-codex.cmd")]);
    let runner = CountingRunner::new(failed());
    let run = |spec: CommandSpec| runner.run(spec);
    let first = codex(Some(&run), None, None, &host, &FakeFiles::default()).unwrap();
    let second = codex(Some(&run), None, None, &host, &FakeFiles::default()).unwrap();
    assert_eq!(first, second);
    assert_eq!(first, "env-codex.cmd");
}

#[test]
fn codex_resolver_configured_path_bypasses_cache() {
    let _serial = serial();
    let host = posix(&[("CODEX_EXECUTABLE", "env-codex.cmd")]);
    let files = FakeFiles::with(&[NODE]);
    let run = |_: CommandSpec| Ok(failed());
    assert_eq!(
        codex(Some(&run), None, None, &host, &files).unwrap(),
        "env-codex.cmd"
    );
    assert_eq!(
        codex(Some(&run), None, Some(NODE), &host, &files).unwrap(),
        NODE
    );
    assert_eq!(
        codex(Some(&run), None, None, &host, &files).unwrap(),
        "env-codex.cmd",
        "Cache should not be polluted by configuredPath call"
    );
}

#[test]
fn codex_resolver_reset_clears_state() {
    let _serial = serial();
    let run = |_: CommandSpec| Ok(failed());
    let first = posix(&[("CODEX_EXECUTABLE", "first.cmd")]);
    assert_eq!(
        codex(Some(&run), None, None, &first, &FakeFiles::default()).unwrap(),
        "first.cmd"
    );
    reset_codex_executable_cache_for_tests();
    let second = posix(&[("CODEX_EXECUTABLE", "second.cmd")]);
    assert_eq!(
        codex(Some(&run), None, None, &second, &FakeFiles::default()).unwrap(),
        "second.cmd"
    );
}

/// The reference spawns a real `.cmd` on Windows; this checks the command it would run.
#[test]
fn spawn_codex_process_wraps_cmd_in_cmd_exe_on_windows() {
    let codex_path = "C:\\Users\\Example\\AppData\\Roaming\\npm\\codex.cmd";
    let host = host(Platform::Win32, &[]);
    let spec = build_spawn_spec(
        codex_path,
        &args(&["exec", "--help"]),
        Platform::Win32,
        &host,
    )
    .unwrap();
    assert_eq!(spec.executable, "cmd.exe");
    assert_eq!(
        spec.args,
        args(&["/d", "/s", "/c", "call", codex_path, "exec", "--help"])
    );
}

/// The reference runs `echo`; `printf` is one of the tools these tests may launch.
#[cfg(unix)]
#[test]
fn spawn_codex_process_uses_executable_directly_on_non_windows() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().to_string_lossy().into_owned();
    let platform = Platform::current();
    let host = Host::new(
        platform,
        Env::from_pairs(platform, [("PATH", "/usr/bin:/bin")]),
        "/home/u",
        &cwd,
    );
    let mut child = spawn_codex_process(
        "printf",
        &args(&["hello"]),
        &CodexSpawnOptions::default(),
        &host,
    )
    .unwrap();
    let _ = child.kill();
    let _ = child.wait();
}

#[test]
fn spawn_codex_process_rejects_executable_candidates_with_injected_commands_or_args() {
    for executable in UNSAFE_EXECUTABLES {
        for platform in [Platform::Linux, Platform::Win32] {
            let error = spawn_codex_process(
                executable,
                &args(&["exec"]),
                &CodexSpawnOptions::default(),
                &host(platform, &[]),
            )
            .unwrap_err();
            rejects_as_unsafe(&error.message);
        }
    }
}

#[test]
fn codex_resolver_changed_environment_invalidates_cached_selection_without_a_reset() {
    let _serial = serial();
    let run = |_: CommandSpec| Ok(failed());
    let files = FakeFiles::default();
    let first = posix(&[("CODEX_EXECUTABLE", "first-fake")]);
    assert_eq!(
        codex(Some(&run), None, None, &first, &files).unwrap(),
        "first-fake"
    );
    let second = posix(&[("CODEX_EXECUTABLE", "second-fake")]);
    assert_eq!(
        codex(Some(&run), None, None, &second, &files).unwrap(),
        "second-fake"
    );
    let missing = posix(&[("CODEX_EXECUTABLE", "/missing/explicit/codex")]);
    let error = codex(Some(&run), None, None, &missing, &files).unwrap_err();
    assert!(error.contains("does not exist"), "{error}");
}

#[test]
fn codex_resolver_missing_configured_executable_cannot_fall_back_to_cached_or_env_selection() {
    let _serial = serial();
    let run = |_: CommandSpec| Ok(failed());
    let files = FakeFiles::default();
    let host = posix(&[("CODEX_EXECUTABLE", "env-fake")]);
    codex(Some(&run), None, None, &host, &files).unwrap();
    let error = codex(
        Some(&run),
        None,
        Some("/missing/explicit/codex"),
        &host,
        &files,
    )
    .unwrap_err();
    assert!(error.contains("does not exist"), "{error}");
    assert_eq!(
        codex(Some(&run), None, None, &host, &files).unwrap(),
        "env-fake"
    );
}

#[test]
fn codex_resolver_relative_explicit_paths_use_the_requested_workspace() {
    let _serial = serial();
    let run = |_: CommandSpec| Ok(failed());
    let root = "/tmp/ubume-relative-executable-1";
    let target = format!("{root}/fake codex");
    let files = FakeFiles::with(&[root, &target]);
    let unused = posix(&[("CODEX_EXECUTABLE", "unused-env-fake")]);
    assert_eq!(
        codex(
            Some(&run),
            Some(root),
            Some("./fake codex"),
            &unused,
            &files
        )
        .unwrap(),
        target
    );
    let relative = posix(&[("CODEX_EXECUTABLE", "./fake codex")]);
    assert_eq!(
        codex(Some(&run), Some(root), None, &relative, &files).unwrap(),
        target
    );
    let other = format!("{root}/other");
    let error = codex(Some(&run), Some(&other), None, &relative, &files).unwrap_err();
    assert!(error.contains("does not exist"), "{error}");
}

// ─── antigravityExecutable.test.ts ──────────────────────────────────────────────

fn agy(
    run: Option<&(dyn Fn(CommandSpec) -> Result<CommandResult, String> + Sync)>,
    configured_path: Option<&str>,
    host: &Host,
) -> Result<String, String> {
    resolve_agy_executable(
        AgyResolveOptions {
            cwd: None,
            configured_path,
            run_command: run,
        },
        host,
        &FakeFiles::default(),
    )
}

#[test]
fn agy_resolver_bare_fallback_returns_agy_when_where_exe_finds_nothing() {
    let _serial = serial();
    let run = |_: CommandSpec| Ok(failed());
    assert_eq!(agy(Some(&run), None, &posix(&[])).unwrap(), "agy");
}

#[test]
fn agy_resolver_agy_executable_env_override_is_respected() {
    let _serial = serial();
    let runner = CountingRunner::new(command_result(CommandStatus::Completed, 0, "agy\n"));
    let run = |spec: CommandSpec| runner.run(spec);
    for platform in [Platform::Linux, Platform::Win32] {
        reset_agy_executable_cache_for_tests();
        let host = host(platform, &[("AGY_EXECUTABLE", "agy-custom")]);
        assert_eq!(agy(Some(&run), None, &host).unwrap(), "agy-custom");
    }
    assert!(
        !runner
            .executables
            .lock()
            .unwrap()
            .iter()
            .any(|executable| executable == "where.exe")
    );
}

#[test]
fn agy_resolver_re_resolves_the_environment_instead_of_retaining_another_account_executable() {
    let _serial = serial();
    let runner = CountingRunner::new(failed());
    let run = |spec: CommandSpec| runner.run(spec);
    agy(Some(&run), None, &posix(&[])).unwrap();
    let other = posix(&[("AGY_EXECUTABLE", "agy-other-account")]);
    assert_eq!(agy(Some(&run), None, &other).unwrap(), "agy-other-account");
    assert_eq!(runner.count(), 1);
}

#[test]
fn agy_resolver_configured_path_bypasses_cache() {
    let _serial = serial();
    let run = |_: CommandSpec| Ok(failed());
    let host = posix(&[]);
    let first = agy(Some(&run), None, &host).unwrap();
    let second = agy(Some(&run), Some("agy-override"), &host).unwrap();
    assert_eq!(first, "agy");
    assert_eq!(second, "agy-override");
}
