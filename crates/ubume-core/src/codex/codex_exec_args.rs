//! The exact argument vector for `codex exec`, built from the effective runtime configuration
//! and what the installed Codex command-line tool accepts. Nothing is spawned here.

use ubume_json::Value;

use crate::codex::codex_capabilities::CodexCliCapabilities;
use crate::config::runtime_types::{
    Personality, ResolvedApprovalPolicy, ResolvedRuntimeConfig, ResolvedSandboxMode, ServiceTier,
};
use crate::config::settings::Mode;
use crate::external_sessions::types::is_safe_native_session_id;
use crate::path::Flavor;
use crate::provider_runtime::types::{ProviderImageAttachment, RunIntent};

crate::string_enum! {
    /// How the runtime policy reaches the Codex tool.
    pub enum CodexLaunchStrategy {
        /// `--ask-for-approval` and `--sandbox`.
        DirectFlags = "direct-flags",
        /// `-c key=value` overrides, mixed with whichever direct flag exists.
        ConfigOverrides = "config-overrides",
        /// `--full-auto`, for never-ask with full access.
        FullAuto = "full-auto",
        /// The installed tool cannot represent the request.
        Fail = "fail",
    }
}

/// What a `codex exec` argument vector is built from.
#[derive(Debug, Clone, Copy)]
pub struct BuildCodexExecArgsOptions<'a> {
    pub runtime: &'a ResolvedRuntimeConfig,
    /// The workspace passed as `--cd`.
    pub cwd: &'a str,
    /// The app's own working directory, the base a relative image path is resolved against
    /// when `cwd` is itself relative.
    pub process_cwd: &'a str,
    /// The path rules of the host, for resolving image paths.
    pub flavor: Flavor,
    /// Whether to ask for JSON events; `None` means yes.
    pub structured_output: Option<bool>,
    pub image_attachments: Option<&'a [ProviderImageAttachment]>,
    /// A Codex thread to resume; an empty string counts as none.
    pub native_session_id: Option<&'a str>,
    /// A plan run forces a read-only sandbox with untrusted approvals.
    pub run_intent: Option<RunIntent>,
}

/// An argument vector and the strategy it uses for the runtime policy. The strategy is never
/// [`CodexLaunchStrategy::Fail`]: a refusal is an `Err` carrying the message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodexExecArgs {
    pub args: Vec<String>,
    pub strategy: CodexLaunchStrategy,
}

/// `/[\u0000-\u001f\u007f]/`.
fn has_control_char(text: &str) -> bool {
    text.chars().any(|c| c <= '\u{1f}' || c == '\u{7f}')
}

/// `/^[A-Za-z0-9_-]+$/`.
fn is_safe_reasoning(text: &str) -> bool {
    !text.is_empty()
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// Refuses an empty working directory or one holding a control character.
fn sanitize_working_directory(cwd: &str) -> Result<&str, String> {
    if cwd.is_empty() || has_control_char(cwd) {
        return Err("Invalid workspace directory path (contains control characters).".to_string());
    }
    Ok(cwd)
}

/// An image path made absolute against the workspace; `None` when it is empty or holds a
/// control character.
fn safe_image_arg_path(
    options: &BuildCodexExecArgsOptions<'_>,
    image_path: &str,
    cwd: &str,
) -> Option<String> {
    if image_path.is_empty() || has_control_char(image_path) {
        return None;
    }
    Some(if options.flavor.is_absolute(image_path) {
        image_path.to_string()
    } else {
        options
            .flavor
            .resolve(options.process_cwd, &[cwd, image_path])
    })
}

fn is_full_auto_runtime(runtime: &ResolvedRuntimeConfig) -> bool {
    runtime.policy.approval_policy == ResolvedApprovalPolicy::Never
        && runtime.policy.sandbox_mode == ResolvedSandboxMode::DangerFullAccess
}

fn capability_summary(capabilities: &CodexCliCapabilities) -> String {
    let supported: Vec<&str> = [
        (capabilities.ask_for_approval, "--ask-for-approval"),
        (capabilities.sandbox, "--sandbox"),
        (capabilities.config, "--config/-c"),
        (capabilities.full_auto, "--full-auto"),
    ]
    .into_iter()
    .filter_map(|(present, flag)| present.then_some(flag))
    .collect();
    if supported.is_empty() {
        "none".to_string()
    } else {
        supported.join(", ")
    }
}

fn runtime_failure_message(
    runtime: &ResolvedRuntimeConfig,
    capabilities: &CodexCliCapabilities,
) -> String {
    [
        "Installed Codex CLI cannot safely apply the requested runtime configuration.".to_string(),
        format!(
            "Requested approval policy: {}.",
            runtime.policy.approval_policy.id()
        ),
        format!(
            "Requested sandbox mode: {}.",
            runtime.policy.sandbox_mode.id()
        ),
        format!(
            "Detected launch controls: {}.",
            capability_summary(capabilities)
        ),
        "Update Codex or choose a runtime configuration that your installed CLI can represent."
            .to_string(),
    ]
    .join("\n")
}

fn runtime_policy_args(
    runtime: &ResolvedRuntimeConfig,
    capabilities: &CodexCliCapabilities,
) -> Result<CodexExecArgs, String> {
    let approval = runtime.policy.approval_policy.id();
    let sandbox = runtime.policy.sandbox_mode.id();
    let mut args: Vec<String> = Vec::new();

    if capabilities.ask_for_approval && capabilities.sandbox {
        args.extend(["--ask-for-approval".into(), approval.into()]);
        args.extend(["--sandbox".into(), sandbox.into()]);
        return Ok(CodexExecArgs {
            args,
            strategy: CodexLaunchStrategy::DirectFlags,
        });
    }

    if is_full_auto_runtime(runtime) && capabilities.full_auto {
        args.push("--full-auto".into());
        return Ok(CodexExecArgs {
            args,
            strategy: CodexLaunchStrategy::FullAuto,
        });
    }

    if capabilities.config {
        if capabilities.ask_for_approval {
            args.extend(["--ask-for-approval".into(), approval.into()]);
        } else {
            args.extend(["-c".into(), format!("approval_policy={approval}")]);
        }
        if capabilities.sandbox {
            args.extend(["--sandbox".into(), sandbox.into()]);
        } else {
            args.extend(["-c".into(), format!("sandbox_mode={sandbox}")]);
        }
        return Ok(CodexExecArgs {
            args,
            strategy: CodexLaunchStrategy::ConfigOverrides,
        });
    }

    Err(runtime_failure_message(runtime, capabilities))
}

/// `JSON.stringify` of one string.
fn json_string(value: &str) -> String {
    ubume_json::stringify(&Value::String(value.to_string()))
}

/// `JSON.stringify` of a list of strings.
fn json_strings(values: &[String]) -> String {
    ubume_json::stringify(&Value::Array(
        values.iter().cloned().map(Value::String).collect(),
    ))
}

/// Builds the argument vector without spawning anything. Refuses, with a message for the
/// user, when the installed tool cannot represent the requested reasoning level, images or
/// runtime policy, or when the session to resume has an unsafe identifier.
pub fn build_codex_exec_args(
    options: &BuildCodexExecArgsOptions<'_>,
    capabilities: &CodexCliCapabilities,
) -> Result<CodexExecArgs, String> {
    let planned;
    let runtime = if options.run_intent == Some(RunIntent::Plan) {
        let mut forced = options.runtime.clone();
        forced.mode = Mode::Suggest;
        forced.policy.sandbox_mode = ResolvedSandboxMode::ReadOnly;
        forced.policy.approval_policy = ResolvedApprovalPolicy::Untrusted;
        planned = forced;
        &planned
    } else {
        options.runtime
    };
    let policy = &runtime.policy;
    let cwd = sanitize_working_directory(options.cwd)?;
    if runtime.model.is_empty()
        || runtime.model.starts_with('-')
        || has_control_char(&runtime.model)
    {
        return Err("Invalid Codex model identifier.".to_string());
    }
    let level = Some(&runtime.reasoning_level).filter(|level| !level.is_empty());
    if level.is_some_and(|level| !is_safe_reasoning(level)) {
        return Err("Invalid Codex reasoning effort.".to_string());
    }
    let images = options.image_attachments.unwrap_or(&[]);
    let mut safe_images: Vec<String> = Vec::with_capacity(images.len());
    for attachment in images {
        match safe_image_arg_path(options, &attachment.path, cwd) {
            Some(path) => safe_images.push(path),
            None => return Err("Invalid image attachment path.".to_string()),
        }
    }
    let session_id = options.native_session_id.filter(|id| !id.is_empty());
    let structured = options.structured_output.unwrap_or(true);

    if let Some(session_id) = session_id
        && !is_safe_native_session_id(session_id)
    {
        return Err("Invalid native session identifier.".to_string());
    }

    if let (Some(session_id), Some(resume)) = (session_id, capabilities.resume.as_ref())
        && (images.is_empty() || resume.image)
    {
        let mut args: Vec<String> = vec!["exec".into(), "resume".into()];
        if structured {
            args.push(resume.json_flag.id().into());
        }
        if resume.skip_git {
            args.push("--skip-git-repo-check".into());
        }
        args.extend(["--model".into(), runtime.model.clone()]);
        let mut config = |key: &str, value: String| {
            args.push("--config".into());
            args.push(format!("{key}={value}"));
        };
        config("approval_policy", json_string(policy.approval_policy.id()));
        config("sandbox_mode", json_string(policy.sandbox_mode.id()));
        // Without a level Codex uses its own default, or the one in the user's configuration.
        if let Some(level) = level {
            config("model_reasoning_effort", json_string(level));
        }
        config(
            "sandbox_workspace_write.writable_roots",
            json_strings(&policy.writable_roots),
        );
        if policy.network_access {
            config("sandbox_workspace_write.network_access", "true".into());
        }
        if policy.service_tier != ServiceTier::Flex {
            config("service_tier", json_string(policy.service_tier.id()));
        }
        if policy.personality != Personality::None {
            config("personality", json_string(policy.personality.id()));
        }
        for image_path in &safe_images {
            args.extend(["--image".into(), image_path.clone()]);
        }
        args.extend([session_id.to_string(), "-".into()]);
        return Ok(CodexExecArgs {
            args,
            strategy: CodexLaunchStrategy::ConfigOverrides,
        });
    }

    if !images.is_empty() && capabilities.image == Some(false) {
        return Err(
            "Installed Codex CLI does not support image attachments. Update Codex or remove the image from the prompt."
                .to_string(),
        );
    }

    let mut args: Vec<String> = vec!["exec".into()];
    if structured {
        args.push("--experimental-json".into());
    }
    args.extend([
        "--skip-git-repo-check".into(),
        "--cd".into(),
        cwd.to_string(),
        "--model".into(),
        runtime.model.clone(),
    ]);

    if !capabilities.config {
        return Err([
            match level {
                Some(level) => format!(
                    "Installed Codex CLI cannot safely apply the selected reasoning level \"{level}\"."
                ),
                None => "Installed Codex CLI cannot safely apply Ubume's settings.".to_string(),
            },
            format!(
                "Detected launch controls: {}.",
                capability_summary(capabilities)
            ),
            "This Codex version does not support --config / -c overrides.".to_string(),
        ]
        .join("\n"));
    }

    if let Some(level) = level {
        args.extend([
            "--config".into(),
            format!("model_reasoning_effort={}", json_string(level)),
        ]);
    }

    let policy_args = runtime_policy_args(runtime, capabilities)?;
    args.extend(policy_args.args);

    for image_path in &safe_images {
        args.extend(["--image".into(), image_path.clone()]);
    }

    if policy.network_access {
        args.extend([
            "--config".into(),
            "sandbox_workspace_write.network_access=true".into(),
        ]);
    }

    if !policy.writable_roots.is_empty() {
        args.extend([
            "--config".into(),
            format!(
                "sandbox_workspace_write.writable_roots={}",
                json_strings(&policy.writable_roots)
            ),
        ]);
    }

    if policy.service_tier != ServiceTier::Flex {
        args.extend([
            "--config".into(),
            format!("service_tier={}", policy.service_tier.id()),
        ]);
    }

    if policy.personality != Personality::None {
        args.extend([
            "--config".into(),
            format!("personality={}", policy.personality.id()),
        ]);
    }

    args.push("-".into());
    Ok(CodexExecArgs {
        args,
        strategy: policy_args.strategy,
    })
}
