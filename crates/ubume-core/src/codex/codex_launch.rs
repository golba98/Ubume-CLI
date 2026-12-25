//! Prepares a `codex exec` launch without starting it: the executable, the options it is
//! assumed or found to accept, and the argument vector. Ordinary runs assume the current
//! command-line interface; an explicit probe or a resumed session reads the help output.

use crate::codex::codex_capabilities::{CodexCliCapabilities, get_codex_cli_capabilities};
use crate::codex::codex_exec_args::{
    BuildCodexExecArgsOptions, CodexExecArgs, CodexLaunchStrategy, build_codex_exec_args,
};
use crate::executables::codex_executable::{LaunchError, resolve_codex_executable};
use crate::executables::executable_resolver::CachedExecutableOptions;
use crate::host::Host;
use crate::perf::profiler as perf;
use crate::process::process_validation::RealFiles;

/// What a current Codex accepts, assumed when no probe runs so an ordinary run does not wait
/// for the help output.
pub fn modern_codex_cli_capabilities() -> CodexCliCapabilities {
    CodexCliCapabilities {
        ask_for_approval: false,
        sandbox: false,
        config: true,
        full_auto: false,
        image: Some(true),
        resume: None,
    }
}

crate::string_enum! {
    /// Where the code that asked for the launch lives, for diagnostics.
    pub enum ResponsibleModuleKind {
        Src = "src",
        BuiltArtifact = "built-artifact",
        Other = "other",
    }
}

/// How the app was started, from the launcher's environment variables.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CodexLaunchContext {
    /// `UBUME_LAUNCH_KIND`.
    pub launch_kind: Option<String>,
    /// `UBUME_PACKAGE_ROOT`.
    pub package_root: Option<String>,
    /// `UBUME_LAUNCHER_SCRIPT`.
    pub launcher_script: Option<String>,
}

/// A prepared launch. `args` is the refusal message when the installed tool cannot apply
/// the requested runtime settings; the other fields are filled in either way.
#[derive(Debug, Clone, PartialEq)]
pub struct CodexExecLaunch {
    pub args: Result<CodexExecArgs, String>,
    pub executable: String,
    pub capabilities: CodexCliCapabilities,
    pub responsible_module_path: String,
    pub responsible_module_kind: ResponsibleModuleKind,
    pub launch_context: CodexLaunchContext,
}

/// What [`prepare_codex_exec_launch`] is asked to prepare.
#[derive(Debug, Clone, Copy)]
pub struct PrepareCodexExecLaunchOptions<'a> {
    /// The argument-vector options; `exec.cwd` is also where a relative executable is
    /// resolved from.
    pub exec: BuildCodexExecArgsOptions<'a>,
    /// Read the help output instead of assuming the current interface.
    pub probe_capabilities: Option<bool>,
    /// The configured Codex executable.
    pub codex_command_path: Option<&'a str>,
}

/// Resolves the executable from the configured path and the workspace folder.
pub type ResolveExecutableFn<'a> =
    &'a (dyn Fn(Option<&str>, &str) -> Result<String, LaunchError> + Sync);
/// Finds what an executable accepts.
pub type CapabilitiesFn<'a> =
    &'a (dyn Fn(&str) -> Result<CodexCliCapabilities, LaunchError> + Sync);

/// Replacements for the parts of [`prepare_codex_exec_launch`] that touch the system.
#[derive(Clone, Copy, Default)]
pub struct PrepareCodexExecLaunchDependencies<'a> {
    /// The executable resolver; Codex's own when absent.
    pub resolve_executable: Option<ResolveExecutableFn<'a>>,
    /// The capability probe; the cached help-output probe when absent.
    pub get_capabilities: Option<CapabilitiesFn<'a>>,
    /// Receives the launch description when `UBUME_DEBUG_CODEX_LAUNCH` is `1`; nothing is
    /// written without one.
    pub diagnostics_logger: Option<&'a dyn Fn(&str)>,
}

fn decode_percent(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && let Some(hex) = text.get(index + 1..index + 3)
            && let Ok(byte) = u8::from_str_radix(hex, 16)
        {
            out.push(byte);
            index += 3;
            continue;
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8(out).ok()
}

/// Removes `.` and `..` segments from an absolute URL path, as URL parsing does.
fn remove_dot_segments(path: &str) -> String {
    let mut segments: Vec<&str> = Vec::new();
    let parts: Vec<&str> = path.split('/').skip(1).collect();
    let last = parts.len().saturating_sub(1);
    for (index, part) in parts.iter().enumerate() {
        match *part {
            "." | "%2e" | "%2E" => {
                if index == last {
                    segments.push("");
                }
            }
            ".." | ".%2e" | ".%2E" | "%2e." | "%2E." | "%2e%2e" | "%2E%2E" | "%2e%2E"
            | "%2E%2e" => {
                segments.pop();
                if index == last {
                    segments.push("");
                }
            }
            other => segments.push(other),
        }
    }
    format!("/{}", segments.join("/"))
}

/// `fileURLToPath` for the module locations the app passes: `file://` with an empty or
/// `localhost` host and an absolute path. Errors carry Node's messages.
fn file_url_to_path(url: &str, host: &Host) -> Result<String, LaunchError> {
    let invalid = |code: &str, message: &str| LaunchError {
        code: Some(code.to_string()),
        message: message.to_string(),
    };
    let rest = url
        .get(5..)
        .ok_or_else(|| invalid("ERR_INVALID_URL", "Invalid URL"))?
        .replace('\\', "/");
    let (authority, path) = match rest.strip_prefix("//") {
        Some(after) => match after.find('/') {
            Some(slash) => (after[..slash].to_string(), after[slash..].to_string()),
            None => (after.to_string(), "/".to_string()),
        },
        None => (
            String::new(),
            if rest.starts_with('/') {
                rest.clone()
            } else {
                format!("/{rest}")
            },
        ),
    };
    let path = path
        .split(['?', '#'])
        .next()
        .unwrap_or_default()
        .replace(' ', "%20");
    let path = remove_dot_segments(&path);
    let hostname = authority.to_lowercase();
    let hostname = if hostname == "localhost" {
        String::new()
    } else {
        hostname
    };
    let lower = path.to_lowercase();
    if host.platform.is_windows() {
        if lower.contains("%2f") || lower.contains("%5c") {
            return Err(invalid(
                "ERR_INVALID_FILE_URL_PATH",
                "File URL path must not include encoded \\ or / characters",
            ));
        }
        let decoded = decode_percent(&path.replace('/', "\\"))
            .ok_or_else(|| invalid("ERR_INVALID_URL", "URI malformed"))?;
        if !hostname.is_empty() {
            return Ok(format!("\\\\{hostname}{decoded}"));
        }
        let mut scalars = decoded.chars().skip(1);
        let letter = scalars.next();
        let colon = scalars.next();
        if !letter.is_some_and(|letter| letter.is_ascii_alphabetic()) || colon != Some(':') {
            return Err(invalid(
                "ERR_INVALID_FILE_URL_PATH",
                "File URL path must be absolute",
            ));
        }
        return Ok(decoded.chars().skip(1).collect());
    }
    if !hostname.is_empty() {
        return Err(invalid(
            "ERR_INVALID_FILE_URL_HOST",
            &format!(
                "File URL host must be \"localhost\" or empty on {}",
                host.platform.node_name()
            ),
        ));
    }
    if lower.contains("%2f") {
        return Err(invalid(
            "ERR_INVALID_FILE_URL_PATH",
            "File URL path must not include encoded / characters",
        ));
    }
    decode_percent(&path).ok_or_else(|| invalid("ERR_INVALID_URL", "URI malformed"))
}

/// The file behind a module location: a Windows drive URL becomes a backslash path, other
/// `file:` URLs become local paths, and anything else is returned as it is.
pub fn resolve_responsible_module_path(
    module_url: &str,
    host: &Host,
) -> Result<String, LaunchError> {
    if !module_url.starts_with("file:") {
        return Ok(module_url.to_string());
    }
    if let Some(after) = module_url.strip_prefix("file:///") {
        let bytes = after.as_bytes();
        if bytes.len() >= 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && bytes[2] == b'/'
        {
            // `.*` stops at the first line terminator.
            let line = after
                .split(['\n', '\r', '\u{2028}', '\u{2029}'])
                .next()
                .unwrap_or_default();
            return Ok(line.replace('/', "\\"));
        }
    }
    file_url_to_path(module_url, host)
}

fn has_folder(path: &str, names: &[&str]) -> bool {
    let lower = path.to_ascii_lowercase();
    names.iter().any(|name| {
        let bytes = lower.as_bytes();
        let name = name.as_bytes();
        (0..bytes.len()).any(|start| {
            let end = start + 1 + name.len();
            matches!(bytes[start], b'/' | b'\\')
                && bytes.get(start + 1..end) == Some(name)
                && matches!(bytes.get(end), Some(b'/' | b'\\'))
        })
    })
}

/// Whether a module path is source, a built artifact or something else.
pub fn classify_responsible_module(module_path: &str) -> ResponsibleModuleKind {
    if has_folder(module_path, &["src"]) {
        ResponsibleModuleKind::Src
    } else if has_folder(module_path, &["dist", "build", "out", "lib"]) {
        ResponsibleModuleKind::BuiltArtifact
    } else {
        ResponsibleModuleKind::Other
    }
}

fn launch_diagnostics(
    options: &BuildCodexExecArgsOptions<'_>,
    prepared: &CodexExecLaunch,
    args: &CodexExecArgs,
) -> String {
    let capabilities = &prepared.capabilities;
    let context = &prepared.launch_context;
    let unknown = |value: &Option<String>| value.clone().unwrap_or_else(|| "unknown".to_string());
    let argv = ubume_json::stringify(&ubume_json::Value::Array(
        args.args
            .iter()
            .cloned()
            .map(ubume_json::Value::String)
            .collect(),
    ));
    [
        "[ubume] codex launch debug".to_string(),
        format!(
            "  responsible module: {} ({})",
            prepared.responsible_module_path,
            prepared.responsible_module_kind.id()
        ),
        format!("  launch kind: {}", unknown(&context.launch_kind)),
        format!("  package root: {}", unknown(&context.package_root)),
        format!("  launcher script: {}", unknown(&context.launcher_script)),
        format!("  resolved executable: {}", prepared.executable),
        "  capabilities:".to_string(),
        format!("    askForApproval={}", capabilities.ask_for_approval),
        format!("    sandbox={}", capabilities.sandbox),
        format!("    config={}", capabilities.config),
        format!("    fullAuto={}", capabilities.full_auto),
        format!("  chosen strategy: {}", args.strategy.id()),
        format!(
            "  structured output: {}",
            options.structured_output.unwrap_or(true)
        ),
        format!("  runtime model: {}", options.runtime.model),
        format!("  runtime mode: {}", options.runtime.mode.id()),
        format!("  final argv: {argv}"),
    ]
    .join("\n")
}

/// Resolves the executable, settles what it accepts and builds the argument vector, without
/// starting anything. A failed resolution or probe is an error; settings the tool cannot
/// apply are a refusal inside the result. A resumed session probes the help output and
/// falls back to the assumed interface when that fails.
pub fn prepare_codex_exec_launch(
    options: &PrepareCodexExecLaunchOptions<'_>,
    responsible_module_url: &str,
    dependencies: &PrepareCodexExecLaunchDependencies<'_>,
    host: &Host,
) -> Result<CodexExecLaunch, LaunchError> {
    let exec = &options.exec;
    perf::mark("exec_resolve_start");
    let executable = match dependencies.resolve_executable {
        Some(resolve) => resolve(options.codex_command_path, exec.cwd)?,
        None => resolve_codex_executable(
            CachedExecutableOptions {
                run_command: None,
                cwd: Some(exec.cwd),
                configured_path: options.codex_command_path,
            },
            host,
            &RealFiles,
        )
        .map_err(|message| LaunchError {
            code: None,
            message,
        })?,
    };
    perf::mark("exec_resolve_end");
    perf::mark("caps_probe_start");
    let probe = |executable: &str| match dependencies.get_capabilities {
        Some(get) => get(executable),
        None => get_codex_cli_capabilities(executable, host),
    };
    let capabilities = if exec.native_session_id.is_some_and(|id| !id.is_empty()) {
        probe(&executable).unwrap_or_else(|_| modern_codex_cli_capabilities())
    } else if options.probe_capabilities == Some(true) {
        probe(&executable)?
    } else {
        modern_codex_cli_capabilities()
    };
    perf::mark("caps_probe_end");
    let args = build_codex_exec_args(exec, &capabilities);
    let responsible_module_path = resolve_responsible_module_path(responsible_module_url, host)?;
    let responsible_module_kind = classify_responsible_module(&responsible_module_path);
    let launch_context = CodexLaunchContext {
        launch_kind: host.env.get("UBUME_LAUNCH_KIND").map(str::to_string),
        package_root: host.env.get("UBUME_PACKAGE_ROOT").map(str::to_string),
        launcher_script: host.env.get("UBUME_LAUNCHER_SCRIPT").map(str::to_string),
    };
    let prepared = CodexExecLaunch {
        args,
        executable,
        capabilities,
        responsible_module_path,
        responsible_module_kind,
        launch_context,
    };
    if let (Ok(args), Some(logger)) = (&prepared.args, dependencies.diagnostics_logger)
        && host.env.get("UBUME_DEBUG_CODEX_LAUNCH") == Some("1")
    {
        logger(&launch_diagnostics(exec, &prepared, args));
    }
    Ok(prepared)
}

/// The strategy of a prepared launch, or `fail` when it was refused.
pub fn launch_strategy(launch: &CodexExecLaunch) -> CodexLaunchStrategy {
    launch
        .args
        .as_ref()
        .map_or(CodexLaunchStrategy::Fail, |args| args.strategy)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::runtime_config::{
        default_runtime_config, normalize_runtime_config, resolve_runtime_config,
    };
    use crate::config::runtime_types::{
        ApprovalPolicy, PartialRuntimeConfig, PartialRuntimePolicy, SandboxMode,
    };
    use crate::env::{Env, Platform};

    fn host(platform: Platform, env: &[(&str, &str)]) -> Host {
        Host::new(
            platform,
            Env::from_pairs(platform, env.iter().copied()),
            "/home/u",
            "/work",
        )
    }

    #[test]
    fn module_paths_are_resolved_and_classified() {
        let posix = host(Platform::Linux, &[]);
        let windows = host(Platform::Win32, &[]);
        assert_eq!(
            resolve_responsible_module_path(
                "file:///C:/project/src/core/providers/codexSubprocess.ts",
                &posix
            )
            .unwrap(),
            "C:\\project\\src\\core\\providers\\codexSubprocess.ts"
        );
        assert_eq!(
            resolve_responsible_module_path("file:///repo/with%20space/dist/x.js", &posix).unwrap(),
            "/repo/with space/dist/x.js"
        );
        assert_eq!(
            resolve_responsible_module_path("internal:module", &windows).unwrap(),
            "internal:module"
        );
        assert_eq!(
            classify_responsible_module("C:\\project\\SRC\\x.ts"),
            ResponsibleModuleKind::Src
        );
        assert_eq!(
            classify_responsible_module("/opt/app/dist/x.js"),
            ResponsibleModuleKind::BuiltArtifact
        );
        assert_eq!(
            classify_responsible_module("/opt/app/source/x.js"),
            ResponsibleModuleKind::Other
        );
    }

    #[test]
    fn the_launch_context_comes_from_the_launcher_variables() {
        let host = host(
            Platform::Linux,
            &[("UBUME_LAUNCH_KIND", "npm"), ("UBUME_PACKAGE_ROOT", "/pkg")],
        );
        let runtime = resolve_runtime_config(&default_runtime_config(), Platform::Linux);
        let resolve = |_: Option<&str>, _: &str| Ok("codex".to_string());
        let launch = prepare_codex_exec_launch(
            &PrepareCodexExecLaunchOptions {
                exec: BuildCodexExecArgsOptions {
                    runtime: &runtime,
                    cwd: "/work",
                    process_cwd: "/work",
                    flavor: crate::path::Flavor::Posix,
                    structured_output: None,
                    image_attachments: None,
                    native_session_id: None,
                    run_intent: None,
                },
                probe_capabilities: None,
                codex_command_path: None,
            },
            "file:///app/src/core/providers/codexSubprocess.ts",
            &PrepareCodexExecLaunchDependencies {
                resolve_executable: Some(&resolve),
                ..PrepareCodexExecLaunchDependencies::default()
            },
            &host,
        )
        .unwrap();
        assert_eq!(
            launch.launch_context,
            CodexLaunchContext {
                launch_kind: Some("npm".into()),
                package_root: Some("/pkg".into()),
                launcher_script: None,
            }
        );
        assert_eq!(launch.responsible_module_kind, ResponsibleModuleKind::Src);
    }

    fn runtime(
        model: &str,
        approval: ApprovalPolicy,
        sandbox: SandboxMode,
    ) -> crate::config::runtime_types::ResolvedRuntimeConfig {
        let partial = PartialRuntimeConfig {
            model: Some(model.to_string()),
            reasoning_level: Some("medium".to_string()),
            policy: Some(PartialRuntimePolicy {
                approval_policy: Some(approval),
                sandbox_mode: Some(sandbox),
                ..PartialRuntimePolicy::default()
            }),
            ..PartialRuntimeConfig::default()
        };
        resolve_runtime_config(
            &normalize_runtime_config(&partial, Platform::Linux),
            Platform::Linux,
        )
    }

    fn exec_options<'a>(
        runtime: &'a crate::config::runtime_types::ResolvedRuntimeConfig,
        structured_output: bool,
    ) -> BuildCodexExecArgsOptions<'a> {
        BuildCodexExecArgsOptions {
            runtime,
            cwd: "C:/repo",
            process_cwd: "/work",
            flavor: crate::path::Flavor::Posix,
            structured_output: Some(structured_output),
            image_attachments: None,
            native_session_id: None,
            run_intent: None,
        }
    }

    const SUBPROCESS_MODULE: &str = "file:///C:/repo/src/core/providers/codexSubprocess.ts";

    #[test]
    fn prepares_a_shared_launch_plan_with_resolved_executable_strategy_and_source_metadata() {
        let capabilities = CodexCliCapabilities {
            ask_for_approval: false,
            sandbox: true,
            config: true,
            full_auto: true,
            image: None,
            resume: None,
        };
        let runtime = runtime(
            "gpt-5.4",
            ApprovalPolicy::OnRequest,
            SandboxMode::WorkspaceWrite,
        );
        let resolve = |_: Option<&str>, _: &str| Ok("C:/tools/codex.cmd".to_string());
        let probe = |_: &str| Ok(capabilities.clone());
        let result = prepare_codex_exec_launch(
            &PrepareCodexExecLaunchOptions {
                exec: exec_options(&runtime, false),
                probe_capabilities: Some(true),
                codex_command_path: None,
            },
            "file:///C:/project/src/core/providers/codexSubprocess.ts",
            &PrepareCodexExecLaunchDependencies {
                resolve_executable: Some(&resolve),
                get_capabilities: Some(&probe),
                diagnostics_logger: None,
            },
            &host(Platform::Linux, &[]),
        )
        .unwrap();

        assert_eq!(
            result,
            CodexExecLaunch {
                args: Ok(CodexExecArgs {
                    args: [
                        "exec",
                        "--skip-git-repo-check",
                        "--cd",
                        "C:/repo",
                        "--model",
                        "gpt-5.4",
                        "--config",
                        "model_reasoning_effort=\"medium\"",
                        "-c",
                        "approval_policy=on-request",
                        "--sandbox",
                        "workspace-write",
                        "-",
                    ]
                    .map(str::to_string)
                    .to_vec(),
                    strategy: CodexLaunchStrategy::ConfigOverrides,
                }),
                executable: "C:/tools/codex.cmd".to_string(),
                capabilities,
                responsible_module_path: "C:\\project\\src\\core\\providers\\codexSubprocess.ts"
                    .to_string(),
                responsible_module_kind: ResponsibleModuleKind::Src,
                launch_context: CodexLaunchContext::default(),
            }
        );
        assert_eq!(
            launch_strategy(&result),
            CodexLaunchStrategy::ConfigOverrides
        );
    }

    #[test]
    fn launch_diagnostics_are_injectable_and_silent_by_default() {
        let capabilities = CodexCliCapabilities {
            ask_for_approval: false,
            sandbox: true,
            config: true,
            full_auto: true,
            image: None,
            resume: None,
        };
        let runtime = runtime(
            "gpt-5.4",
            ApprovalPolicy::OnRequest,
            SandboxMode::WorkspaceWrite,
        );
        let debug = host(Platform::Linux, &[("UBUME_DEBUG_CODEX_LAUNCH", "1")]);
        let resolve = |_: Option<&str>, _: &str| Ok("C:/tools/codex.cmd".to_string());
        let probe = |_: &str| Ok(capabilities.clone());
        let options = PrepareCodexExecLaunchOptions {
            exec: exec_options(&runtime, true),
            probe_capabilities: None,
            codex_command_path: None,
        };

        let silent = prepare_codex_exec_launch(
            &options,
            SUBPROCESS_MODULE,
            &PrepareCodexExecLaunchDependencies {
                resolve_executable: Some(&resolve),
                get_capabilities: Some(&probe),
                diagnostics_logger: None,
            },
            &debug,
        );
        assert!(silent.is_ok_and(|launch| launch.args.is_ok()));

        let diagnostics = std::sync::Mutex::new(Vec::<String>::new());
        let logger = |message: &str| diagnostics.lock().unwrap().push(message.to_string());
        prepare_codex_exec_launch(
            &options,
            SUBPROCESS_MODULE,
            &PrepareCodexExecLaunchDependencies {
                resolve_executable: Some(&resolve),
                get_capabilities: Some(&probe),
                diagnostics_logger: Some(&logger),
            },
            &debug,
        )
        .unwrap();
        let diagnostics = diagnostics.into_inner().unwrap();
        assert_eq!(diagnostics.len(), 1);
        assert!(diagnostics[0].contains("[ubume] codex launch debug"));

        // Without the debug variable the logger is never called.
        let quiet = std::sync::Mutex::new(0);
        let counter = |_: &str| *quiet.lock().unwrap() += 1;
        prepare_codex_exec_launch(
            &options,
            SUBPROCESS_MODULE,
            &PrepareCodexExecLaunchDependencies {
                resolve_executable: Some(&resolve),
                get_capabilities: Some(&probe),
                diagnostics_logger: Some(&counter),
            },
            &host(Platform::Linux, &[]),
        )
        .unwrap();
        assert_eq!(quiet.into_inner().unwrap(), 0);
    }

    #[test]
    fn uses_modern_codex_capabilities_by_default_without_probing_help_output() {
        let probes = std::sync::atomic::AtomicUsize::new(0);
        let runtime = runtime(
            "gpt-5.4-mini",
            ApprovalPolicy::Never,
            SandboxMode::DangerFullAccess,
        );
        let resolve = |_: Option<&str>, _: &str| Ok("codex.cmd".to_string());
        let probe = |_: &str| -> Result<CodexCliCapabilities, LaunchError> {
            probes.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Err(LaunchError {
                code: None,
                message: "capability probe should not run".to_string(),
            })
        };
        let result = prepare_codex_exec_launch(
            &PrepareCodexExecLaunchOptions {
                exec: exec_options(&runtime, true),
                probe_capabilities: None,
                codex_command_path: None,
            },
            SUBPROCESS_MODULE,
            &PrepareCodexExecLaunchDependencies {
                resolve_executable: Some(&resolve),
                get_capabilities: Some(&probe),
                diagnostics_logger: None,
            },
            &host(Platform::Linux, &[]),
        );
        assert!(result.is_ok_and(|launch| launch.args.is_ok()));
        assert_eq!(probes.load(std::sync::atomic::Ordering::SeqCst), 0);
    }

    #[test]
    fn can_explicitly_probe_capabilities_for_compatibility_fallback() {
        let probes = std::sync::atomic::AtomicUsize::new(0);
        let capabilities = CodexCliCapabilities {
            ask_for_approval: false,
            sandbox: false,
            config: true,
            full_auto: false,
            image: None,
            resume: None,
        };
        let runtime = runtime(
            "gpt-5.4-mini",
            ApprovalPolicy::OnRequest,
            SandboxMode::WorkspaceWrite,
        );
        let resolve = |_: Option<&str>, _: &str| Ok("codex.cmd".to_string());
        let probe = |_: &str| {
            probes.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(capabilities.clone())
        };
        let result = prepare_codex_exec_launch(
            &PrepareCodexExecLaunchOptions {
                exec: exec_options(&runtime, false),
                probe_capabilities: Some(true),
                codex_command_path: None,
            },
            SUBPROCESS_MODULE,
            &PrepareCodexExecLaunchDependencies {
                resolve_executable: Some(&resolve),
                get_capabilities: Some(&probe),
                diagnostics_logger: None,
            },
            &host(Platform::Linux, &[]),
        )
        .unwrap();
        assert_eq!(probes.load(std::sync::atomic::Ordering::SeqCst), 1);
        let args = result.args.unwrap().args;
        assert_eq!(
            args[args.len() - 5..],
            [
                "-c",
                "approval_policy=on-request",
                "-c",
                "sandbox_mode=workspace-write",
                "-",
            ]
        );
    }
}
