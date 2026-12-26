//! How this session was launched (an installed `ubume` or a development checkout), the status
//! text describing it, and the guarded command that restarts the app in another workspace.

use std::fs;

use crate::env::Env;
use crate::host::Host;
use crate::version::channel::{LOCAL_DEV_CHANNEL, UBUME_CHANNEL_ENV, is_local_dev_channel};
use crate::workspace::workspace_guard::resolve_workspace_path;
use crate::workspace::workspace_root::normalize_workspace_root;

crate::string_enum! {
    /// Whether the app was started by the installed launcher or from a development checkout.
    pub enum LaunchKind {
        InstalledBin = "installed-bin",
        DevRun = "dev-run",
    }
}

/// The workspace and launcher of this session, and the command that starts it again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchContext {
    /// The workspace this session works in.
    pub workspace_root: String,
    /// The folder of the app's own package.
    pub package_root: String,
    /// How the session was started.
    pub launch_kind: LaunchKind,
    /// The launcher script, always known for an installed launch.
    pub launcher_script_path: Option<String>,
    /// The program that starts the app again.
    pub relaunch_executable: String,
    /// The arguments given to [`LaunchContext::relaunch_executable`].
    pub relaunch_args: Vec<String>,
}

/// What [`resolve_launch_context`] knows about the running process. The entry point fills it
/// in; tests build it by hand.
#[derive(Debug, Clone, Default)]
pub struct ResolveLaunchContextOptions {
    /// The environment to read; the host's when absent.
    pub env: Option<Env>,
    /// The workspace; else `CODEX_WORKSPACE_ROOT`, else the working directory.
    pub workspace_root: Option<String>,
    /// The package's own folder, used when `UBUME_PACKAGE_ROOT` is unset.
    pub package_root: String,
    /// The running executable.
    pub exec_path: String,
    /// Whether the process runs under Bun.
    pub has_bun_runtime: bool,
    /// The command-line arguments to pass on when relaunching.
    pub forward_args: Vec<String>,
}

/// The workspace shown by `/workspace` and the summary printed with it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceCommandContext {
    /// The active workspace.
    pub root: String,
    /// The text from [`build_workspace_status_message`].
    pub summary_message: String,
}

/// The command that restarts the app in another workspace: what to run, where and with which
/// environment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceRelaunchPlan {
    /// The program to run.
    pub executable: String,
    /// Its arguments.
    pub args: Vec<String>,
    /// The folder to run it in: the target workspace.
    pub cwd: String,
    /// The whole environment to give it.
    pub env: Env,
    /// The workspace the new session opens.
    pub target_workspace_root: String,
}

/// Whether a relaunch may happen now, and why not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelaunchGuard {
    /// Whether the relaunch may go ahead.
    pub allowed: bool,
    /// Why not, when it may not.
    pub message: Option<String>,
}

const WORKSPACE_ROOT_ENV: &str = "CODEX_WORKSPACE_ROOT";
const LAUNCH_KIND_ENV: &str = "UBUME_LAUNCH_KIND";
const PACKAGE_ROOT_ENV: &str = "UBUME_PACKAGE_ROOT";
const LAUNCHER_SCRIPT_ENV: &str = "UBUME_LAUNCHER_SCRIPT";
const RELAUNCH_EXECUTABLE_ENV: &str = "UBUME_RELAUNCH_EXECUTABLE";
const RELAUNCH_ARGS_ENV: &str = "UBUME_RELAUNCH_ARGS";

/// The relaunch arguments recorded by the launcher: a JSON array of strings, or `None`.
fn parse_relaunch_args(raw: Option<&str>) -> Option<Vec<String>> {
    let value = ubume_text::js::trim(raw?);
    if value.is_empty() {
        return None;
    }
    let parsed = ubume_json::parse(value).ok()?;
    parsed
        .as_array()?
        .iter()
        .map(|item| item.as_str().map(str::to_string))
        .collect()
}

fn is_bun_executable(exec_path: &str, host: &Host) -> bool {
    host.flavor()
        .basename(exec_path, None)
        .to_lowercase()
        .starts_with("bun")
}

/// Describes the launcher and workspace of this session from `options` and the launcher's
/// environment variables, which take precedence where set.
pub fn resolve_launch_context(options: &ResolveLaunchContextOptions, host: &Host) -> LaunchContext {
    let env = options.env.as_ref().unwrap_or(&host.env);
    let workspace_root = normalize_workspace_root(
        options
            .workspace_root
            .as_deref()
            .or_else(|| env.get(WORKSPACE_ROOT_ENV))
            .unwrap_or(&host.cwd),
        host,
    );
    let package_root = normalize_workspace_root(
        env.get(PACKAGE_ROOT_ENV).unwrap_or(&options.package_root),
        host,
    );
    let installed = env.get(LAUNCH_KIND_ENV) == Some(LaunchKind::InstalledBin.id());
    let launcher_script_path = env.get_trimmed(LAUNCHER_SCRIPT_ENV).map(str::to_string);
    let env_relaunch_executable = env.get_trimmed(RELAUNCH_EXECUTABLE_ENV).map(str::to_string);
    let env_relaunch_args =
        parse_relaunch_args(env.get(RELAUNCH_ARGS_ENV)).filter(|args| !args.is_empty());

    if installed {
        let script =
            launcher_script_path.unwrap_or_else(|| host.join(&[&package_root, "bin", "ubume.js"]));
        let relaunch_args = env_relaunch_args.unwrap_or_else(|| {
            std::iter::once(script.clone())
                .chain(options.forward_args.iter().cloned())
                .collect()
        });
        return LaunchContext {
            workspace_root,
            package_root,
            launch_kind: LaunchKind::InstalledBin,
            launcher_script_path: Some(script),
            relaunch_executable: env_relaunch_executable
                .unwrap_or_else(|| options.exec_path.clone()),
            relaunch_args,
        };
    }

    let relaunch_executable = env_relaunch_executable.unwrap_or_else(|| {
        if options.has_bun_runtime || is_bun_executable(&options.exec_path, host) {
            options.exec_path.clone()
        } else {
            "bun".to_string()
        }
    });
    let relaunch_args = env_relaunch_args.unwrap_or_else(|| {
        let mut args = vec![
            "run".to_string(),
            "--silent".to_string(),
            host.join(&[&package_root, "src", "index.tsx"]),
        ];
        if !options.forward_args.is_empty() {
            args.push("--".to_string());
            args.extend(options.forward_args.iter().cloned());
        }
        args
    });
    LaunchContext {
        workspace_root,
        package_root,
        launch_kind: LaunchKind::DevRun,
        launcher_script_path,
        relaunch_executable,
        relaunch_args,
    }
}

/// The workspace and its status text for `/workspace`; nothing changes directory.
pub fn build_workspace_command_context(launch_context: &LaunchContext) -> WorkspaceCommandContext {
    WorkspaceCommandContext {
        root: launch_context.workspace_root.clone(),
        summary_message: build_workspace_status_message(launch_context),
    }
}

/// The status text naming the workspace and how this session was launched.
pub fn build_workspace_status_message(launch_context: &LaunchContext) -> String {
    let mode = match launch_context.launch_kind {
        LaunchKind::InstalledBin => "installed ubume",
        LaunchKind::DevRun => "dev/repo launch",
    };
    let mut lines = vec![
        "Active workspace:".to_string(),
        format!("  {}", launch_context.workspace_root),
        String::new(),
        format!("Launch mode: {mode}"),
        String::new(),
    ];
    let advice: &[&str] = match launch_context.launch_kind {
        LaunchKind::DevRun => &[
            "This session was started from a local dev launch.",
            "Recommended setup:",
            "  npm run install:dev-bin",
            "  which ubume-dev",
            "  cd <target-folder>",
            "  ubume-dev",
            "",
            "Quick recovery from here:",
            "  /workspace relaunch <path>",
        ],
        LaunchKind::InstalledBin => &[
            "This session is locked to the folder where you launched ubume.",
            "Use /workspace relaunch <path> to restart into another folder from inside this UI.",
        ],
    };
    lines.extend(advice.iter().map(|line| (*line).to_string()));
    lines.join("\n")
}

/// Refuses a relaunch while work is running, so no process or workspace is abandoned.
pub fn guard_workspace_relaunch(busy: bool) -> RelaunchGuard {
    if !busy {
        return RelaunchGuard {
            allowed: true,
            message: None,
        };
    }
    RelaunchGuard {
        allowed: false,
        message: Some(
            "Finish the current run before relaunching into another workspace.".to_string(),
        ),
    }
}

fn build_relaunch_env(
    launch_context: &LaunchContext,
    target_workspace_root: &str,
    base_env: &Env,
) -> Env {
    let mut env = base_env.clone();
    env.set(WORKSPACE_ROOT_ENV, target_workspace_root);
    env.set(LAUNCH_KIND_ENV, launch_context.launch_kind.id());
    env.set(PACKAGE_ROOT_ENV, &launch_context.package_root);
    env.set(
        LAUNCHER_SCRIPT_ENV,
        launch_context.launcher_script_path.as_deref().unwrap_or(""),
    );
    env.set(RELAUNCH_EXECUTABLE_ENV, &launch_context.relaunch_executable);
    env.set(
        RELAUNCH_ARGS_ENV,
        &ubume_json::stringify(&ubume_json::json!(launch_context.relaunch_args)),
    );
    if is_local_dev_channel(base_env) {
        env.set(UBUME_CHANNEL_ENV, LOCAL_DEV_CHANNEL);
    }
    env
}

/// Builds the command that restarts the app in `target_input`, resolved against the current
/// workspace, without running it. The target must be an existing folder.
pub fn create_workspace_relaunch_plan(
    target_input: &str,
    launch_context: &LaunchContext,
    base_env: &Env,
    host: &Host,
) -> Result<WorkspaceRelaunchPlan, String> {
    let trimmed_target = ubume_text::js::trim(target_input);
    if trimmed_target.is_empty() {
        return Err("Usage: /workspace relaunch <path>".to_string());
    }
    let target_workspace_root = normalize_workspace_root(
        &resolve_workspace_path(trimmed_target, &launch_context.workspace_root, host),
        host,
    );
    let Ok(metadata) = fs::metadata(&target_workspace_root) else {
        return Err(format!(
            "Workspace relaunch failed: {target_workspace_root} does not exist."
        ));
    };
    if !metadata.is_dir() {
        return Err(format!(
            "Workspace relaunch failed: {target_workspace_root} is not a directory."
        ));
    }
    Ok(WorkspaceRelaunchPlan {
        executable: launch_context.relaunch_executable.clone(),
        args: launch_context.relaunch_args.clone(),
        cwd: target_workspace_root.clone(),
        env: build_relaunch_env(launch_context, &target_workspace_root, base_env),
        target_workspace_root,
    })
}
