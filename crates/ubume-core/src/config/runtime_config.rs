//! Runtime configuration behaviour: defaults, normalizing, merging, diffing, resolving the
//! values a mode leaves to inherit, writable roots, and the status texts built from it.
//!
//! The data types live in [`super::runtime_types`] and are re-exported here.
//!
//! Writable roots are compared by a key that ignores case on Windows and for any path
//! spelled with a drive letter or as a network path, so every function that deduplicates
//! roots takes the [`Platform`] the app runs on.

pub use super::runtime_types::*;

use std::collections::HashSet;

use ubume_json::Tri;
use ubume_text::js;

use super::settings::{
    AVAILABLE_BACKENDS, DEFAULT_REASONING_LEVEL, Mode, format_backend_label, format_mode_label,
    format_reasoning_label,
};
use crate::env::Platform;
use crate::path::Flavor;
use crate::workspace::project_instructions::ProjectInstructionsLoadResult;

/// What a status text needs to know beyond the runtime configuration itself.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RuntimeStatusContext {
    /// The workspace root shown in the text.
    pub workspace_root: String,
    /// Tokens used so far in the conversation, when known.
    pub tokens_used: Option<f64>,
    /// The outcome of loading the project's instructions, when it was looked for.
    pub project_instructions: Option<ProjectInstructionsLoadResult>,
}

/// The built-in runtime configuration every layer is merged onto.
pub fn default_runtime_config() -> RuntimeConfig {
    RuntimeConfig::default()
}

// ─── Path helpers ────────────────────────────────────────────────────────────

/// `^[A-Za-z]:[\\/]`.
pub(crate) fn starts_with_drive_and_separator(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/')
}

/// Whether `value` follows Windows path rules: a drive prefix, a network prefix, or any
/// backslash at all.
fn uses_windows_rules(value: &str) -> bool {
    starts_with_drive_and_separator(value) || value.starts_with("\\\\") || value.contains('\\')
}

/// The key two writable roots are compared by: case is ignored on Windows and for drive
/// and network paths.
fn platform_key(path: &str, platform: Platform) -> String {
    if platform.is_windows() || starts_with_drive_and_separator(path) || path.starts_with("\\\\") {
        path.to_lowercase()
    } else {
        path.to_string()
    }
}

/// Removes trailing separators unless the whole value is a filesystem root.
fn strip_trailing_separators(value: &str, flavor: Flavor) -> String {
    if value == flavor.parse(value).root {
        return value.to_string();
    }
    value.trim_end_matches(['\\', '/']).to_string()
}

/// A path trimmed, normalized by the rules its spelling suggests, and without trailing
/// separators. Blank input gives an empty string.
fn normalize_path_value(value: &str) -> String {
    let trimmed = js::trim(value);
    if trimmed.is_empty() {
        return String::new();
    }
    let flavor = if uses_windows_rules(trimmed) {
        Flavor::Win32
    } else {
        Flavor::Posix
    };
    strip_trailing_separators(&flavor.normalize(trimmed), flavor)
}

/// Normalized writable roots with blanks and duplicates removed, first spelling kept.
fn dedupe_writable_roots(values: &[String], platform: Platform) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut normalized = Vec::new();
    for value in values {
        let trimmed = normalize_path_value(value);
        if trimmed.is_empty() {
            continue;
        }
        if seen.insert(platform_key(&trimmed, platform)) {
            normalized.push(trimmed);
        }
    }
    normalized
}

/// The trimmed text, or `fallback` when it is missing or blank.
fn normalize_runtime_string(candidate: Option<&str>, fallback: &str) -> String {
    match candidate.map(js::trim) {
        Some(trimmed) if !trimmed.is_empty() => trimmed.to_string(),
        _ => fallback.to_string(),
    }
}

/// A command path kept only when it is not blank, trimmed.
fn normalize_command_path(candidate: Option<&String>) -> Option<String> {
    candidate
        .map(|path| js::trim(path))
        .filter(|trimmed| !trimmed.is_empty())
        .map(str::to_string)
}

// ─── Normalizing and merging ─────────────────────────────────────────────────

fn normalize_runtime_policy(
    input: Option<&PartialRuntimePolicy>,
    platform: Platform,
) -> RuntimePolicyConfig {
    let defaults = RuntimePolicyConfig::default();
    let empty = PartialRuntimePolicy::default();
    let input = input.unwrap_or(&empty);
    RuntimePolicyConfig {
        approval_policy: input.approval_policy.unwrap_or(defaults.approval_policy),
        sandbox_mode: input.sandbox_mode.unwrap_or(defaults.sandbox_mode),
        network_access: input.network_access.unwrap_or(defaults.network_access),
        writable_roots: dedupe_writable_roots(
            input
                .writable_roots
                .as_deref()
                .unwrap_or(&defaults.writable_roots),
            platform,
        ),
        service_tier: input.service_tier.unwrap_or(defaults.service_tier),
        personality: input.personality.unwrap_or(defaults.personality),
        allow_external_file_import: input
            .allow_external_file_import
            .unwrap_or(defaults.allow_external_file_import),
        attachment_dir: normalize_runtime_string(
            input.attachment_dir.as_deref(),
            &defaults.attachment_dir,
        ),
    }
}

/// Every field of `config` as a partial configuration.
pub fn runtime_config_as_partial(config: &RuntimeConfig) -> PartialRuntimeConfig {
    let policy = &config.policy;
    PartialRuntimeConfig {
        provider: Some(config.provider.clone()),
        model: Some(config.model.clone()),
        reasoning_level: Some(config.reasoning_level.clone()),
        mode: Some(config.mode),
        plan_mode: Some(config.plan_mode),
        antigravity_command_path: path_patch(config.antigravity_command_path.clone()),
        codex_command_path: path_patch(config.codex_command_path.clone()),
        policy: Some(PartialRuntimePolicy {
            approval_policy: Some(policy.approval_policy),
            sandbox_mode: Some(policy.sandbox_mode),
            network_access: Some(policy.network_access),
            writable_roots: Some(policy.writable_roots.clone()),
            service_tier: Some(policy.service_tier),
            personality: Some(policy.personality),
            allow_external_file_import: Some(policy.allow_external_file_import),
            attachment_dir: Some(policy.attachment_dir.clone()),
        }),
    }
}

/// `^[A-Za-z0-9_-]+$`.
fn is_safe_reasoning_level(level: &str) -> bool {
    !level.is_empty()
        && level
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

/// A complete runtime configuration from a partial one: unknown providers, blank strings
/// and missing fields take their defaults, strings are trimmed, blank command paths are
/// dropped and writable roots are normalized and deduplicated.
pub fn normalize_runtime_config(input: &PartialRuntimeConfig, platform: Platform) -> RuntimeConfig {
    let defaults = RuntimeConfig::default();
    let provider = match input.provider.as_deref() {
        Some(provider) if AVAILABLE_BACKENDS.iter().any(|item| item.id == provider) => {
            provider.to_string()
        }
        _ => defaults.provider.clone(),
    };
    let reasoning_level =
        normalize_runtime_string(input.reasoning_level.as_deref(), &defaults.reasoning_level);
    RuntimeConfig {
        provider,
        model: normalize_runtime_string(input.model.as_deref(), &defaults.model),
        // Only a plain word may travel to the Codex command line: `^[A-Za-z0-9_-]+$`.
        reasoning_level: if is_safe_reasoning_level(&reasoning_level) {
            reasoning_level
        } else {
            DEFAULT_REASONING_LEVEL.to_string()
        },
        mode: input.mode.unwrap_or(defaults.mode),
        plan_mode: input.plan_mode.unwrap_or(defaults.plan_mode),
        antigravity_command_path: normalize_command_path(input.antigravity_command_path.value()),
        // Executable paths must survive normalization; dropping one makes the adapter fall
        // back to CODEX_EXECUTABLE/PATH and silently run a different binary than configured.
        codex_command_path: normalize_command_path(input.codex_command_path.value()),
        policy: normalize_runtime_policy(input.policy.as_ref(), platform),
    }
}

/// [`normalize_runtime_config`] of a complete configuration.
pub fn normalize_full_runtime_config(config: &RuntimeConfig, platform: Platform) -> RuntimeConfig {
    normalize_runtime_config(&runtime_config_as_partial(config), platform)
}

/// `base` with every field `patch` sets replaced, policy fields merged one by one, then
/// normalized.
pub fn merge_runtime_config(
    base: &RuntimeConfig,
    patch: &PartialRuntimeConfig,
    platform: Platform,
) -> RuntimeConfig {
    let mut merged = runtime_config_as_partial(base);
    overlay(&mut merged, patch);
    normalize_runtime_config(&merged, platform)
}

/// Replaces `target` with `value` when `value` is set.
fn set<T: Clone>(target: &mut Option<T>, value: &Option<T>) {
    if value.is_some() {
        target.clone_from(value);
    }
}

/// Replaces `target` with `value` unless `value` is absent: a null clears the path.
fn set_path(target: &mut Tri<String>, value: &Tri<String>) {
    if !value.is_absent() {
        target.clone_from(value);
    }
}

/// A complete configuration's path as a patch field.
fn path_patch(path: Option<String>) -> Tri<String> {
    path.map_or(Tri::Absent, Tri::Value)
}

/// What a patch says about a path that differs between two configurations: the new path,
/// or null when it was removed.
fn path_change(base: &Option<String>, target: &Option<String>) -> Tri<String> {
    match changed(base, target) {
        None => Tri::Absent,
        Some(None) => Tri::Null,
        Some(Some(path)) => Tri::Value(path),
    }
}

/// Copies every field `patch` sets onto `target`.
fn overlay(target: &mut PartialRuntimeConfig, patch: &PartialRuntimeConfig) {
    set(&mut target.provider, &patch.provider);
    set(&mut target.model, &patch.model);
    set(&mut target.reasoning_level, &patch.reasoning_level);
    set(&mut target.mode, &patch.mode);
    set(&mut target.plan_mode, &patch.plan_mode);
    set_path(
        &mut target.antigravity_command_path,
        &patch.antigravity_command_path,
    );
    set_path(&mut target.codex_command_path, &patch.codex_command_path);
    if let Some(policy) = &patch.policy {
        let into = target.policy.get_or_insert_with(Default::default);
        set(&mut into.approval_policy, &policy.approval_policy);
        set(&mut into.sandbox_mode, &policy.sandbox_mode);
        set(&mut into.network_access, &policy.network_access);
        set(&mut into.writable_roots, &policy.writable_roots);
        set(&mut into.service_tier, &policy.service_tier);
        set(&mut into.personality, &policy.personality);
        set(
            &mut into.allow_external_file_import,
            &policy.allow_external_file_import,
        );
        set(&mut into.attachment_dir, &policy.attachment_dir);
    }
}

/// `Some(target)` when it differs from `base`.
fn changed<T: PartialEq + Clone>(base: &T, target: &T) -> Option<T> {
    (base != target).then(|| target.clone())
}

/// The smallest patch that turns `base` into `target`, both normalized first. Of the
/// policy, only the fields a user can change in a session are compared.
///
/// A command path set in `base` but not in `target` cannot be written as a partial
/// configuration, so it is left out of the patch.
pub fn diff_runtime_config(
    base: &RuntimeConfig,
    target: &RuntimeConfig,
    platform: Platform,
) -> PartialRuntimeConfig {
    let base = normalize_full_runtime_config(base, platform);
    let target = normalize_full_runtime_config(target, platform);
    let (from, to) = (&base.policy, &target.policy);
    let policy = PartialRuntimePolicy {
        approval_policy: changed(&from.approval_policy, &to.approval_policy),
        sandbox_mode: changed(&from.sandbox_mode, &to.sandbox_mode),
        network_access: changed(&from.network_access, &to.network_access),
        writable_roots: changed(&from.writable_roots, &to.writable_roots),
        service_tier: changed(&from.service_tier, &to.service_tier),
        personality: changed(&from.personality, &to.personality),
        allow_external_file_import: None,
        attachment_dir: None,
    };
    PartialRuntimeConfig {
        provider: changed(&base.provider, &target.provider),
        model: changed(&base.model, &target.model),
        reasoning_level: changed(&base.reasoning_level, &target.reasoning_level),
        mode: changed(&base.mode, &target.mode),
        plan_mode: changed(&base.plan_mode, &target.plan_mode),
        antigravity_command_path: path_change(
            &base.antigravity_command_path,
            &target.antigravity_command_path,
        ),
        codex_command_path: path_change(&base.codex_command_path, &target.codex_command_path),
        policy: (policy != PartialRuntimePolicy::default()).then_some(policy),
    }
}

// ─── Resolving inherited values ──────────────────────────────────────────────

/// The approval policy a mode implies: every mode asks on request.
fn inherited_approval_policy(_mode: Mode) -> ResolvedApprovalPolicy {
    ResolvedApprovalPolicy::OnRequest
}

/// The sandbox a mode implies: read-only for suggest, workspace writes otherwise.
fn inherited_sandbox_mode(mode: Mode) -> ResolvedSandboxMode {
    match mode {
        Mode::Suggest => ResolvedSandboxMode::ReadOnly,
        Mode::AutoEdit | Mode::FullAuto => ResolvedSandboxMode::WorkspaceWrite,
    }
}

/// The configuration with every inherited value settled from the mode: sandbox and
/// approval policy follow the mode unless set, and network access is on only when enabled.
pub fn resolve_runtime_config(config: &RuntimeConfig, platform: Platform) -> ResolvedRuntimeConfig {
    let normalized = normalize_full_runtime_config(config, platform);
    let sandbox_mode = normalized
        .policy
        .sandbox_mode
        .resolved()
        .unwrap_or_else(|| inherited_sandbox_mode(normalized.mode));
    let approval_policy = normalized
        .policy
        .approval_policy
        .resolved()
        .unwrap_or_else(|| inherited_approval_policy(normalized.mode));
    ResolvedRuntimeConfig {
        provider: normalized.provider,
        model: normalized.model,
        mode: normalized.mode,
        plan_mode: normalized.plan_mode,
        antigravity_command_path: normalized
            .antigravity_command_path
            .filter(|path| !path.is_empty()),
        codex_command_path: normalized
            .codex_command_path
            .filter(|path| !path.is_empty()),
        reasoning_level: normalized.reasoning_level,
        policy: ResolvedRuntimePolicy {
            approval_policy,
            sandbox_mode,
            network_access: normalized.policy.network_access == NetworkAccess::Enabled,
            writable_roots: dedupe_writable_roots(&normalized.policy.writable_roots, platform),
            service_tier: normalized.policy.service_tier,
            personality: normalized.policy.personality,
            allow_external_file_import: normalized.policy.allow_external_file_import,
            attachment_dir: normalized.policy.attachment_dir,
        },
    }
}

// ─── Writable roots ──────────────────────────────────────────────────────────

/// `config` with `root` added to its writable roots, which are normalized and deduplicated.
pub fn add_writable_root(config: &RuntimeConfig, root: &str, platform: Platform) -> RuntimeConfig {
    let mut roots = config.policy.writable_roots.clone();
    roots.push(root.to_string());
    let mut next = config.clone();
    next.policy.writable_roots = dedupe_writable_roots(&roots, platform);
    next
}

/// `config` without any writable root that names the same folder as `root`.
pub fn remove_writable_root(
    config: &RuntimeConfig,
    root: &str,
    platform: Platform,
) -> RuntimeConfig {
    let target_key = platform_key(&normalize_path_value(root), platform);
    let mut next = config.clone();
    next.policy.writable_roots = config
        .policy
        .writable_roots
        .iter()
        .filter(|value| platform_key(&normalize_path_value(value), platform) != target_key)
        .cloned()
        .collect();
    next
}

/// `config` with no writable roots.
pub fn clear_writable_roots(config: &RuntimeConfig) -> RuntimeConfig {
    let mut next = config.clone();
    next.policy.writable_roots = Vec::new();
    next
}

// ─── Labels and status texts ─────────────────────────────────────────────────

/// The label of a settled network access value: "Enabled" or "Disabled".
pub fn format_network_access_flag_label(enabled: bool) -> &'static str {
    if enabled { "Enabled" } else { "Disabled" }
}

/// The short labels the status line shows for a settled configuration.
pub fn build_runtime_summary(runtime: &ResolvedRuntimeConfig) -> RuntimeSummary {
    RuntimeSummary {
        provider_label: format_backend_label(&runtime.provider).to_string(),
        model: runtime.model.clone(),
        model_label: None,
        reasoning_label: format_reasoning_label(&runtime.reasoning_level),
        context_label: None,
        mode_label: format_mode_label(runtime.mode.id()),
        sandbox_label: runtime.policy.sandbox_mode.label().to_string(),
        approval_label: runtime.policy.approval_policy.label().to_string(),
        network_label: if runtime.policy.network_access {
            "Net: on"
        } else {
            "Net: off"
        }
        .to_string(),
        writable_roots_label: format!("Roots: {}", runtime.policy.writable_roots.len()),
    }
}

/// Writable roots as an indented list, or "none".
fn writable_roots_list(roots: &[String], indent: &str) -> String {
    if roots.is_empty() {
        return format!("{indent}- none");
    }
    roots
        .iter()
        .map(|value| format!("{indent}- {value}"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The text of `/permissions`: each policy as configured and as in effect, and the
/// writable roots of both.
pub fn format_permissions_status(
    runtime: &RuntimeConfig,
    resolved: &ResolvedRuntimeConfig,
    workspace_root: &str,
) -> String {
    [
        "Permissions status:".to_string(),
        format!(
            "  Approval policy: configured {}; effective {}",
            runtime.policy.approval_policy.label(),
            resolved.policy.approval_policy.label()
        ),
        format!(
            "  Sandbox mode: configured {}; effective {}",
            runtime.policy.sandbox_mode.label(),
            resolved.policy.sandbox_mode.label()
        ),
        format!(
            "  Network access: configured {}; effective {}",
            runtime.policy.network_access.label(),
            format_network_access_flag_label(resolved.policy.network_access)
        ),
        format!("  Workspace root: {workspace_root}"),
        "  Writable roots:".to_string(),
        "    Configured:".to_string(),
        writable_roots_list(&runtime.policy.writable_roots, "    "),
        "    Effective:".to_string(),
        writable_roots_list(&resolved.policy.writable_roots, "    "),
    ]
    .join("\n")
}

/// The text of `/status` for the runtime: provider, model, mode, policy, workspace,
/// writable roots, tokens used and the project instructions.
pub fn format_runtime_status(
    runtime: &ResolvedRuntimeConfig,
    context: &RuntimeStatusContext,
) -> String {
    let policy = &runtime.policy;
    let mut lines = vec![
        "Runtime status:".to_string(),
        format!("  Provider: {}", format_backend_label(&runtime.provider)),
        format!("  Model: {}", runtime.model),
        format!(
            "  Reasoning: {}",
            format_reasoning_label(&runtime.reasoning_level)
        ),
        format!("  Mode: {}", format_mode_label(runtime.mode.id())),
        format!(
            "  Plan mode: {}",
            format_network_access_flag_label(runtime.plan_mode)
        ),
        format!("  Approval policy: {}", policy.approval_policy.label()),
        format!("  Sandbox mode: {}", policy.sandbox_mode.label()),
        format!(
            "  Network access: {}",
            format_network_access_flag_label(policy.network_access)
        ),
        format!("  Service tier: {}", policy.service_tier.label()),
        format!("  Personality: {}", policy.personality.label()),
        format!("  Workspace root: {}", context.workspace_root),
        "  Writable roots:".to_string(),
        writable_roots_list(&policy.writable_roots, "  "),
    ];
    if let Some(tokens) = context.tokens_used {
        lines.push(format!(
            "  Tokens used: ~{}",
            js::to_locale_string_en_us(tokens)
        ));
    }
    match &context.project_instructions {
        Some(ProjectInstructionsLoadResult::Loaded { instructions }) => {
            lines.push("  Project instructions: loaded".to_string());
            lines.push(format!("  Source: {}", instructions.path));
        }
        Some(ProjectInstructionsLoadResult::Error { path, message }) => {
            lines.push(format!("  Project instructions: error — {message}"));
            lines.push(format!("  Source: {path}"));
        }
        Some(ProjectInstructionsLoadResult::Missing) => {
            lines.push("  Project instructions: none".to_string());
        }
        None => {}
    }
    lines.join("\n")
}

/// The `-c key=value` arguments that pass a settled configuration to the Codex CLI. Without a
/// reasoning level none is passed, so Codex uses its own.
pub fn build_codex_config_overrides(runtime: &ResolvedRuntimeConfig) -> Vec<String> {
    let policy = &runtime.policy;
    let mut overrides = Vec::new();
    if !runtime.reasoning_level.is_empty() {
        overrides.push(format!(
            "model_reasoning_effort={}",
            ubume_json::stringify(&ubume_json::Value::String(runtime.reasoning_level.clone()))
        ));
    }
    overrides.push(format!("approval_policy={}", policy.approval_policy.id()));
    if policy.network_access {
        overrides.push("sandbox_workspace_write.network_access=true".to_string());
    }
    if !policy.writable_roots.is_empty() {
        let roots = ubume_json::Value::Array(
            policy
                .writable_roots
                .iter()
                .cloned()
                .map(ubume_json::Value::String)
                .collect(),
        );
        overrides.push(format!(
            "sandbox_workspace_write.writable_roots={}",
            ubume_json::stringify(&roots)
        ));
    }
    if policy.service_tier != ServiceTier::Flex {
        overrides.push(format!("service_tier={}", policy.service_tier.id()));
    }
    if policy.personality != Personality::None {
        overrides.push(format!("personality={}", policy.personality.id()));
    }
    overrides
}

/// The folder a writable-root command argument names: absolute paths as written, anything
/// else joined to the workspace root by the platform's path rules, then normalized.
pub fn resolve_writable_root_command_path(
    path_value: &str,
    workspace_root: &str,
    platform: Platform,
) -> String {
    let trimmed = js::trim(path_value);
    if trimmed.is_empty() {
        return String::new();
    }
    if starts_with_drive_and_separator(trimmed)
        || trimmed.starts_with("\\\\")
        || trimmed.starts_with('/')
    {
        return normalize_path_value(trimmed);
    }
    let flavor = if platform.is_windows() {
        Flavor::Win32
    } else {
        Flavor::Posix
    };
    normalize_path_value(&flavor.join(&[workspace_root, trimmed]))
}
