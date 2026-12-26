//! Finds the command-line tools the app drives (Claude Code, Antigravity `agy`, Mistral
//! Vibe and any provider executable): configured paths, environment overrides, Windows
//! `where.exe` lookups and known install folders, `PATH` and `PATHEXT` search, and the
//! `cmd.exe` wrapping that Windows `.cmd` and `.bat` shims need.
//!
//! Every function takes the [`Host`] it runs for and a [`FileProbe`] for the file system,
//! so the Windows and Unix rules can be checked on any machine.

use std::sync::{LazyLock, Mutex, PoisonError};

use regex::Regex;
use ubume_text::js;

use crate::env::Platform;
use crate::host::Host;
use crate::process::command_runner::{
    CommandResult, CommandSpec, CommandStatus, CommandStreamHandlers, ShellCommandOptions,
    WindowsSystemBinary, child_environment, resolve_windows_system_binary, run_command,
    run_shell_command,
};
use crate::process::process_validation::{
    ExecutableValidationOptions, FileProbe, RealFiles, normalize_executable_value,
    validate_windows_batch_argument_for_cmd, validate_windows_batch_executable_for_cmd,
};
use crate::terminal::external_editor::temp_dir;

/// Runs a command and returns its result once it has finished; a refused spec is an error.
/// Tests pass a fake; [`default_run_command`] runs the real process.
pub type RunCommandFn<'a> = &'a (dyn Fn(CommandSpec) -> Result<CommandResult, String> + Sync);

/// Runs shell text in a folder with an optional time limit and returns its result.
pub type RunShellCommandFn<'a> =
    &'a (dyn Fn(&str, &str, Option<f64>) -> Result<CommandResult, String> + Sync);

/// Runs `spec` as a real process and waits for its result.
pub fn default_run_command(spec: CommandSpec, host: &Host) -> Result<CommandResult, String> {
    Ok(run_command(spec, CommandStreamHandlers::default(), host)?.wait())
}

/// Runs `command` through the host's shell and waits for its result.
pub fn default_run_shell_command(
    command: &str,
    cwd: &str,
    timeout_ms: Option<f64>,
    host: &Host,
) -> Result<CommandResult, String> {
    let options = ShellCommandOptions {
        cwd: cwd.to_string(),
        timeout_ms,
        ..ShellCommandOptions::default()
    };
    Ok(run_shell_command(command, options, CommandStreamHandlers::default(), host)?.wait())
}

/// What [`resolve_executable`] looks for and where.
#[derive(Clone, Default)]
pub struct ExecutableResolverOptions<'a> {
    /// Runs `where.exe`; the real runner when absent.
    pub run_command: Option<RunCommandFn<'a>>,
    /// The folder relative paths are resolved from; the host's working folder when absent.
    pub cwd: Option<String>,
    /// A path or name the user configured; it wins over everything else.
    pub configured_path: Option<String>,
    /// Environment variables that name the executable, in order.
    pub env_overrides: Vec<String>,
    /// Names to look up, such as `claude.exe`, `claude.cmd`, `claude`.
    pub command_names: Vec<String>,
    /// Folders to try each command name in.
    pub known_path_directories: Vec<String>,
    /// Files to try as they are.
    pub known_file_paths: Vec<String>,
    /// The tool's name in messages and setting names, such as `claude`.
    pub label: String,
    /// Fall back to a bare command name when nothing is found; on when absent.
    pub allow_bare_fallback: Option<bool>,
    /// Only accept a `where.exe` result that exists.
    pub require_resolved_file: bool,
}

fn starts_with_drive_after_quotes(value: &str) -> bool {
    let rest = value
        .trim_start_matches(|scalar| js::is_whitespace(scalar) || scalar == '"' || scalar == '\'');
    let bytes = rest.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

fn validate_configured_executable(
    value: &str,
    label: &str,
    cwd: &str,
    host: &Host,
    files: &dyn FileProbe,
) -> Result<String, String> {
    normalize_executable_value(
        value,
        &ExecutableValidationOptions {
            label,
            cwd: Some(cwd),
            require_existing_path: Some(
                value.contains(['\\', '/']) || starts_with_drive_after_quotes(value),
            ),
            allow_bare_executable: Some(true),
        },
        host,
        files,
    )
}

fn validate_resolved_executable(
    value: &str,
    label: &str,
    cwd: &str,
    host: &Host,
    files: &dyn FileProbe,
) -> Result<String, String> {
    normalize_executable_value(
        value,
        &ExecutableValidationOptions {
            label,
            cwd: Some(cwd),
            require_existing_path: Some(false),
            allow_bare_executable: Some(true),
        },
        host,
        files,
    )
}

/// The non-blank lines of `text`, trimmed, split at any run of line breaks.
fn lines(text: &str) -> impl Iterator<Item = &str> {
    text.split(['\r', '\n'])
        .map(js::trim)
        .filter(|line| !line.is_empty())
}

fn resolve_with_where(
    run: &dyn Fn(CommandSpec) -> Result<CommandResult, String>,
    cwd: &str,
    query: &str,
    require_resolved_file: bool,
    host: &Host,
    files: &dyn FileProbe,
) -> Result<Option<String>, String> {
    // `$PATH:` limits the search to the folders of `PATH`, never the current folder.
    let where_query = if query.contains([':', '\\', '/']) {
        query.to_string()
    } else {
        format!("$PATH:{query}")
    };
    let result = run(CommandSpec {
        executable: resolve_windows_system_binary(WindowsSystemBinary::WhereExe, host, files),
        args: vec![where_query],
        cwd: temp_dir(host),
        env: host
            .platform
            .is_windows()
            .then(|| child_environment(None, host)),
        timeout_ms: Some(5000.0),
        ..CommandSpec::default()
    })?;
    if result.status != CommandStatus::Completed || result.exit_code != Some(0) {
        return Ok(None);
    }
    for line in lines(js::trim(&result.stdout)) {
        let Ok(candidate) =
            validate_resolved_executable(line, "where.exe result", cwd, host, files)
        else {
            continue;
        };
        if !require_resolved_file || files.exists(&candidate) {
            return Ok(Some(candidate));
        }
    }
    Ok(None)
}

/// Resolves an executable's location. In order: the configured path, the environment
/// overrides, a `where.exe` lookup of each command name (which finds nothing off Windows),
/// the known folders, the known files, and finally the bare command name unless that is
/// turned off. Invalid configured values and refused fallbacks are errors.
pub fn resolve_executable(
    options: &ExecutableResolverOptions<'_>,
    host: &Host,
    files: &dyn FileProbe,
) -> Result<String, String> {
    let cwd = options.cwd.as_deref().unwrap_or(&host.cwd);
    let label = options.label.as_str();
    let real_runner = |spec: CommandSpec| default_run_command(spec, host);
    let run: &dyn Fn(CommandSpec) -> Result<CommandResult, String> = match options.run_command {
        Some(run) => run,
        None => &real_runner,
    };

    if let Some(configured) = options
        .configured_path
        .as_deref()
        .filter(|value| !js::trim(value).is_empty())
    {
        return validate_configured_executable(
            configured,
            &format!("{label}CommandPath"),
            cwd,
            host,
            files,
        );
    }

    for name in &options.env_overrides {
        if let Some(value) = host.env.get_trimmed(name) {
            return validate_configured_executable(value, name, cwd, host, files);
        }
    }

    for candidate in &options.command_names {
        if let Some(found) = resolve_with_where(
            run,
            cwd,
            candidate,
            options.require_resolved_file,
            host,
            files,
        )? {
            return Ok(found);
        }
    }

    let flavor = host.flavor();
    let known_label = format!("{label} known executable");
    for dir in &options.known_path_directories {
        for candidate in &options.command_names {
            let path = flavor.join(&[dir, candidate]);
            let validated = validate_resolved_executable(&path, &known_label, cwd, host, files)?;
            if files.exists(&validated) {
                return Ok(validated);
            }
        }
    }

    for candidate in &options.known_file_paths {
        let validated = validate_resolved_executable(candidate, &known_label, cwd, host, files)?;
        if files.exists(&validated) {
            return Ok(validated);
        }
    }

    if options.allow_bare_fallback == Some(false) {
        return Err(format!("{label} executable was not found."));
    }

    let bare_name = options
        .command_names
        .iter()
        .find(|name| !name.contains('.'))
        .or_else(|| options.command_names.first())
        .map_or("", String::as_str);
    validate_resolved_executable(bare_name, &format!("{label} executable"), cwd, host, files)
}

/// An executable and the arguments to start it with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpawnSpec {
    pub executable: String,
    pub args: Vec<String>,
}

/// The launch for a resolved executable. On Windows (`platform`), a `.cmd` or `.bat` file is
/// started through `cmd.exe /d /s /c call`, after refusing `cmd.exe` metacharacters in its
/// path and arguments. Relative paths are resolved from the host's working folder.
pub fn build_spawn_spec(
    executable: &str,
    args: &[String],
    platform: Platform,
    host: &Host,
) -> Result<SpawnSpec, String> {
    build_spawn_spec_with(executable, args, platform, host, &RealFiles)
}

/// [`build_spawn_spec`] with the file system that decides where `cmd.exe` is.
pub fn build_spawn_spec_with(
    executable: &str,
    args: &[String],
    platform: Platform,
    host: &Host,
    files: &dyn FileProbe,
) -> Result<SpawnSpec, String> {
    let validated =
        validate_resolved_executable(executable, "Executable", &host.cwd, host, &NoFiles)?;
    if platform.is_windows() {
        let lower = validated.to_lowercase();
        if lower.ends_with(".cmd") || lower.ends_with(".bat") {
            validate_windows_batch_executable_for_cmd(&validated, "Windows batch executable")?;
            for argument in args {
                validate_windows_batch_argument_for_cmd(argument, "Windows batch argument")?;
            }
            let mut wrapped: Vec<String> = ["/d", "/s", "/c", "call"]
                .iter()
                .map(|part| (*part).to_string())
                .collect();
            wrapped.push(validated);
            wrapped.extend(args.iter().cloned());
            return Ok(SpawnSpec {
                executable: resolve_windows_system_binary(WindowsSystemBinary::CmdExe, host, files),
                args: wrapped,
            });
        }
    }
    Ok(SpawnSpec {
        executable: validated,
        args: args.to_vec(),
    })
}

/// A file system with nothing in it, for validation that never asks whether a path exists.
struct NoFiles;

impl FileProbe for NoFiles {
    fn exists(&self, _path: &str) -> bool {
        false
    }

    fn is_executable(&self, _path: &str) -> bool {
        false
    }
}

/// The launch for a resolved Claude Code executable on the host's platform.
pub fn build_claude_spawn_spec(
    executable: &str,
    args: &[String],
    host: &Host,
) -> Result<SpawnSpec, String> {
    build_spawn_spec(executable, args, host.platform, host)
}

/// The options of the cached resolvers.
#[derive(Clone, Copy, Default)]
pub struct CachedExecutableOptions<'a> {
    /// Runs `where.exe`; the real runner when absent. A given runner bypasses the cache.
    pub run_command: Option<RunCommandFn<'a>>,
    /// The folder relative paths are resolved from; the host's working folder when absent.
    pub cwd: Option<&'a str>,
    /// A path the user configured. A given path bypasses the cache.
    pub configured_path: Option<&'a str>,
}

/// One remembered resolution, valid while its inputs are unchanged.
pub(crate) type ResolutionCache = Mutex<Option<(Vec<Option<String>>, String)>>;

/// Resolves with `resolution`, reusing the last result when the inputs that decide it (the
/// folder, `PATH`, `PATHEXT`, the override variables and the known locations) are unchanged.
/// Only default resolutions are remembered, and only successful ones.
pub(crate) fn resolve_cached(
    cache: &ResolutionCache,
    cacheable: bool,
    resolution: &ExecutableResolverOptions<'_>,
    extra_key: &[Option<String>],
    host: &Host,
    files: &dyn FileProbe,
) -> Result<String, String> {
    let mut key: Vec<Option<String>> = vec![
        Some(resolution.cwd.clone().unwrap_or_else(|| host.cwd.clone())),
        host.env.get("PATH").map(str::to_string),
        host.env.get("PATHEXT").map(str::to_string),
    ];
    key.extend(
        resolution
            .env_overrides
            .iter()
            .map(|name| host.env.get(name).map(str::to_string)),
    );
    key.push(None);
    key.extend(resolution.known_path_directories.iter().cloned().map(Some));
    key.push(None);
    key.extend(resolution.known_file_paths.iter().cloned().map(Some));
    key.push(None);
    key.extend(extra_key.iter().cloned());
    if cacheable
        && let Some((cached_key, executable)) = cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
        && *cached_key == key
    {
        return Ok(executable.clone());
    }
    let result = resolve_executable(resolution, host, files)?;
    if cacheable {
        *cache.lock().unwrap_or_else(PoisonError::into_inner) = Some((key, result.clone()));
    }
    Ok(result)
}

static CLAUDE_CACHE: ResolutionCache = Mutex::new(None);

/// Resolves the Claude Code executable: `CLAUDE_EXECUTABLE`, then a Windows `where.exe`
/// lookup (which finds the real file even when `claude` is shadowed by a PowerShell
/// function), then `%USERPROFILE%\.local\bin` and `%USERPROFILE%\bin`, then the bare name.
/// Default resolutions are remembered while their inputs are unchanged.
pub fn resolve_claude_executable(
    options: CachedExecutableOptions<'_>,
    host: &Host,
    files: &dyn FileProbe,
) -> Result<String, String> {
    let mut known_path_directories = Vec::new();
    if let Some(profile) = host
        .env
        .get("USERPROFILE")
        .filter(|value| !value.is_empty())
    {
        let flavor = host.flavor();
        known_path_directories.push(flavor.join(&[profile, ".local", "bin"]));
        known_path_directories.push(flavor.join(&[profile, "bin"]));
    }
    let resolution = ExecutableResolverOptions {
        run_command: options.run_command,
        cwd: options.cwd.map(str::to_string),
        configured_path: options.configured_path.map(str::to_string),
        env_overrides: vec!["CLAUDE_EXECUTABLE".to_string()],
        command_names: ["claude.exe", "claude.cmd", "claude.bat", "claude"]
            .map(str::to_string)
            .to_vec(),
        known_path_directories,
        label: "claude".to_string(),
        ..ExecutableResolverOptions::default()
    };
    let cacheable =
        options.configured_path.is_none_or(str::is_empty) && options.run_command.is_none();
    resolve_cached(&CLAUDE_CACHE, cacheable, &resolution, &[], host, files)
}

/// Forgets the remembered Claude Code executable.
pub fn reset_claude_executable_cache_for_tests() {
    *CLAUDE_CACHE.lock().unwrap_or_else(PoisonError::into_inner) = None;
}

static GEMINI_NAME: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?i-u:gemini(?:\.(?:exe|cmd|bat))?)$")
        .unwrap_or_else(|error| panic!("invalid pattern: {error}"))
});

/// Whether the file name of `executable` is the removed Gemini CLI.
pub(crate) fn names_gemini_cli(executable: &str) -> bool {
    let name = executable.rsplit(['\\', '/']).next().unwrap_or("");
    GEMINI_NAME.is_match(name)
}

/// The options of [`resolve_agy_executable`].
#[derive(Clone, Copy, Default)]
pub struct AgyResolveOptions<'a> {
    pub cwd: Option<&'a str>,
    /// The `antigravityCommandPath` setting.
    pub configured_path: Option<&'a str>,
    pub run_command: Option<RunCommandFn<'a>>,
}

/// Resolves the Antigravity CLI: the configured path, `AGY_EXECUTABLE`, a Windows
/// `where.exe` lookup of `agy.exe`, `agy.cmd`, `agy.bat` and `agy`, then the bare `agy`.
/// Refuses the removed Gemini CLI. Never remembered, because the right executable depends
/// on the account and folder.
pub fn resolve_agy_executable(
    options: AgyResolveOptions<'_>,
    host: &Host,
    files: &dyn FileProbe,
) -> Result<String, String> {
    let command_names: Vec<String> = if host.platform.is_windows() {
        ["agy.exe", "agy.cmd", "agy.bat", "agy"]
            .map(str::to_string)
            .to_vec()
    } else {
        vec!["agy".to_string()]
    };
    let executable = resolve_executable(
        &ExecutableResolverOptions {
            run_command: options.run_command,
            cwd: options.cwd.map(str::to_string),
            configured_path: options.configured_path.map(str::to_string),
            env_overrides: vec!["AGY_EXECUTABLE".to_string()],
            command_names,
            label: "antigravity".to_string(),
            allow_bare_fallback: Some(true),
            ..ExecutableResolverOptions::default()
        },
        host,
        files,
    )?;
    if names_gemini_cli(&executable) {
        return Err(
            "Google uses Antigravity (agy); the removed Gemini CLI cannot be configured as its executable."
                .to_string(),
        );
    }
    Ok(executable)
}

/// Antigravity resolution keeps no cache; this does nothing and exists for symmetry with
/// the other resolvers.
pub fn reset_agy_executable_cache_for_tests() {}

/// Searches an explicit path, or each `PATH` folder (with each `PATHEXT` extension first on
/// Windows), for an executable. Invalid syntax or no accessible candidate gives `None`.
pub fn find_executable(
    command: &str,
    cwd: &str,
    host: &Host,
    files: &dyn FileProbe,
) -> Option<String> {
    let command = normalize_executable_value(
        command,
        &ExecutableValidationOptions {
            label: "Provider executable",
            cwd: Some(cwd),
            require_existing_path: Some(false),
            allow_bare_executable: Some(true),
        },
        host,
        files,
    )
    .ok()?;
    let flavor = host.flavor();
    let windows = host.platform.is_windows();
    let candidates: Vec<String> = if command.contains(['\\', '/']) {
        vec![if flavor.is_absolute(&command) {
            command.clone()
        } else {
            flavor.resolve(&host.cwd, &[cwd, &command])
        }]
    } else {
        let path_list = host.env.get("PATH").unwrap_or("");
        path_list
            .split(flavor.delimiter())
            .filter(|dir| !dir.is_empty() && *dir != ".")
            .flat_map(|dir| {
                if windows {
                    let extensions = host.env.get("PATHEXT").unwrap_or(".EXE;.CMD;.BAT");
                    let mut list: Vec<String> = extensions
                        .split(';')
                        .map(|extension| {
                            flavor.join(&[dir, &format!("{command}{}", extension.to_lowercase())])
                        })
                        .collect();
                    list.push(flavor.join(&[dir, &command]));
                    list
                } else {
                    vec![flavor.join(&[dir, &command])]
                }
            })
            .collect()
    };
    candidates.into_iter().find(|path| {
        if windows {
            files.exists(path)
        } else {
            // A folder with the right name and the execute bit is not a program.
            files.is_executable(path) && files.is_file(path)
        }
    })
}

/// How long the Mistral Vibe lookup may take.
pub const VIBE_LOOKUP_TIMEOUT_MS: f64 = 5_000.0;

/// The first non-blank output line of a successful run, trimmed.
pub fn first_output_line(result: &CommandResult) -> Option<String> {
    if result.status != CommandStatus::Completed || result.exit_code != Some(0) {
        return None;
    }
    lines(&result.stdout).next().map(str::to_string)
}

/// The options of [`resolve_vibe_executable`].
#[derive(Clone, Copy, Default)]
pub struct VibeResolveOptions<'a> {
    pub cwd: Option<&'a str>,
    /// The platform whose lookup is used; the host's when absent.
    pub platform: Option<Platform>,
    /// Runs `command -v vibe` off Windows; the real shell when absent.
    pub run_shell_command: Option<RunShellCommandFn<'a>>,
    /// Runs `where.exe vibe` on Windows; the real runner when absent.
    pub run_command: Option<RunCommandFn<'a>>,
}

/// Resolves Mistral Vibe: `VIBE_EXECUTABLE` when set (an invalid value is an error),
/// otherwise a time-limited `where.exe vibe` on Windows or `command -v vibe` elsewhere.
/// Nothing found, or an unusable result, gives `None`.
pub fn resolve_vibe_executable(
    options: VibeResolveOptions<'_>,
    host: &Host,
    files: &dyn FileProbe,
) -> Result<Option<String>, String> {
    let cwd = options.cwd.unwrap_or(&host.cwd);
    let platform = options.platform.unwrap_or(host.platform);
    let validation = ExecutableValidationOptions {
        label: "Mistral Vibe executable",
        cwd: Some(cwd),
        allow_bare_executable: Some(true),
        ..ExecutableValidationOptions::default()
    };
    if let Some(configured) = host.env.get_trimmed("VIBE_EXECUTABLE") {
        return normalize_executable_value(configured, &validation, host, files).map(Some);
    }

    let result = if platform.is_windows() {
        let spec = CommandSpec {
            executable: resolve_windows_system_binary(WindowsSystemBinary::WhereExe, host, files),
            args: vec!["$PATH:vibe".to_string()],
            cwd: temp_dir(host),
            timeout_ms: Some(VIBE_LOOKUP_TIMEOUT_MS),
            ..CommandSpec::default()
        };
        match options.run_command {
            Some(run) => run(spec)?,
            None => default_run_command(spec, host)?,
        }
    } else {
        match options.run_shell_command {
            Some(run) => run("command -v vibe", cwd, Some(VIBE_LOOKUP_TIMEOUT_MS))?,
            None => default_run_shell_command(
                "command -v vibe",
                cwd,
                Some(VIBE_LOOKUP_TIMEOUT_MS),
                host,
            )?,
        }
    };
    let Some(candidate) = first_output_line(&result) else {
        return Ok(None);
    };
    Ok(normalize_executable_value(&candidate, &validation, host, files).ok())
}
