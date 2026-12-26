//! Replays `parity/core/config_layers_runtime.ts` and ports the cases of
//! `src/config/runtimeConfig.test.ts`.

use serde::Deserialize;
use ubume_core::Platform;
use ubume_core::config::runtime_config::*;
use ubume_core::config::settings::{DEFAULT_REASONING_LEVEL, Mode};
use ubume_core::workspace::project_instructions::{
    ProjectInstructions, ProjectInstructionsLoadResult,
};
use ubume_json::{Object, Tri, Value};
use ubume_testkit::{Report, load_golden, reference_reasoning};

/// A partial configuration from the JSON object the reference was given.
fn partial_from_json(value: &Value) -> PartialRuntimeConfig {
    let text = |key: &str| value.get(key).and_then(Value::as_str).map(str::to_string);
    let policy = value.get("policy").map(|policy| {
        let text = |key: &str| policy.get(key).and_then(Value::as_str);
        PartialRuntimePolicy {
            approval_policy: text("approvalPolicy").map(|id| ApprovalPolicy::from_id(id).unwrap()),
            sandbox_mode: text("sandboxMode").map(|id| SandboxMode::from_id(id).unwrap()),
            network_access: text("networkAccess").map(|id| NetworkAccess::from_id(id).unwrap()),
            writable_roots: policy.get("writableRoots").map(|roots| {
                roots
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|root| root.as_str().unwrap().to_string())
                    .collect()
            }),
            service_tier: text("serviceTier").map(|id| ServiceTier::from_id(id).unwrap()),
            personality: text("personality").map(|id| Personality::from_id(id).unwrap()),
            allow_external_file_import: policy
                .get("allowExternalFileImport")
                .map(|flag| flag.as_bool().unwrap()),
            attachment_dir: text("attachmentDir").map(str::to_string),
        }
    });
    PartialRuntimeConfig {
        provider: text("provider"),
        model: text("model"),
        reasoning_level: text("reasoningLevel"),
        mode: text("mode").map(|id| Mode::from_id(&id).unwrap()),
        plan_mode: value.get("planMode").map(|flag| flag.as_bool().unwrap()),
        antigravity_command_path: text("antigravityCommandPath").map_or(Tri::Absent, Tri::Value),
        codex_command_path: text("codexCommandPath").map_or(Tri::Absent, Tri::Value),
        policy,
    }
}

/// A partial configuration as `JSON.stringify` writes the reference's diff.
fn partial_to_json(partial: &PartialRuntimeConfig) -> String {
    let mut object = Object::new();
    let mut put = |key: &str, value: Option<Value>| {
        if let Some(value) = value {
            object.insert(key.to_string(), value);
        }
    };
    let text = |value: &Option<String>| value.clone().map(Value::String);
    put("provider", text(&partial.provider));
    put("model", text(&partial.model));
    put("reasoningLevel", text(&partial.reasoning_level));
    put(
        "mode",
        partial.mode.map(|mode| Value::String(mode.id().into())),
    );
    put("planMode", partial.plan_mode.map(Value::Bool));
    put(
        "antigravityCommandPath",
        partial
            .antigravity_command_path
            .value()
            .cloned()
            .map(Value::String),
    );
    put(
        "codexCommandPath",
        partial
            .codex_command_path
            .value()
            .cloned()
            .map(Value::String),
    );
    if let Some(policy) = &partial.policy {
        let mut inner = Object::new();
        let mut set = |key: &str, value: Option<Value>| {
            if let Some(value) = value {
                inner.insert(key.to_string(), value);
            }
        };
        let id = |value: Option<&'static str>| value.map(|id| Value::String(id.to_string()));
        set(
            "approvalPolicy",
            id(policy.approval_policy.map(|value| value.id())),
        );
        set(
            "sandboxMode",
            id(policy.sandbox_mode.map(|value| value.id())),
        );
        set(
            "networkAccess",
            id(policy.network_access.map(|value| value.id())),
        );
        set(
            "writableRoots",
            policy
                .writable_roots
                .as_ref()
                .map(|roots| Value::Array(roots.iter().cloned().map(Value::String).collect())),
        );
        set(
            "serviceTier",
            id(policy.service_tier.map(|value| value.id())),
        );
        set(
            "personality",
            id(policy.personality.map(|value| value.id())),
        );
        set(
            "allowExternalFileImport",
            policy.allow_external_file_import.map(Value::Bool),
        );
        set(
            "attachmentDir",
            policy.attachment_dir.clone().map(Value::String),
        );
        put("policy", Some(Value::Object(inner)));
    }
    ubume_json::stringify(&Value::Object(object))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Summary {
    provider_label: String,
    model: String,
    reasoning_label: String,
    mode_label: String,
    sandbox_label: String,
    approval_label: String,
    network_label: String,
    writable_roots_label: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Case {
    platform: String,
    partial: Value,
    base: RuntimeConfig,
    target: RuntimeConfig,
    root_arg: String,
    remove_arg: String,
    workspace: String,
    context: Value,
    normalized: RuntimeConfig,
    merged: RuntimeConfig,
    merged_onto_normalized: RuntimeConfig,
    diff: String,
    resolved: String,
    resolved_normalized: String,
    added: RuntimeConfig,
    removed: RuntimeConfig,
    cleared: RuntimeConfig,
    summary: Summary,
    permissions: String,
    status: String,
    overrides: Vec<String>,
    command_path: String,
}

#[derive(Deserialize)]
struct Kind {
    cases: Vec<Case>,
}

#[derive(Deserialize)]
struct Golden {
    posix: Kind,
    win32: Kind,
}

fn context_from_json(value: &Value) -> RuntimeStatusContext {
    RuntimeStatusContext {
        workspace_root: value["workspaceRoot"].as_str().unwrap().to_string(),
        tokens_used: value.get("tokensUsed").and_then(Value::as_f64),
        project_instructions: value
            .get("projectInstructions")
            .filter(|instructions| !instructions.is_null())
            .map(|instructions| serde_json::from_value(instructions.clone()).unwrap()),
    }
}

/// `runtime` with the reference's built-in level where it has none.
fn as_reference(mut runtime: RuntimeConfig) -> RuntimeConfig {
    runtime.reasoning_level = reference_reasoning(&runtime.reasoning_level);
    runtime
}

/// `runtime` with the reference's built-in level where its own cannot be used.
fn with_usable_level(runtime: &RuntimeConfig, platform: Platform) -> RuntimeConfig {
    let level = PartialRuntimeConfig {
        reasoning_level: Some(runtime.reasoning_level.clone()),
        ..PartialRuntimeConfig::default()
    };
    let usable = !normalize_runtime_config(&level, platform)
        .reasoning_level
        .is_empty();
    RuntimeConfig {
        reasoning_level: match usable {
            true => runtime.reasoning_level.clone(),
            false => reference_reasoning(""),
        },
        ..runtime.clone()
    }
}

fn replay(name: &str, cases: &[Case]) {
    let mut report = Report::default();
    for (index, case) in cases.iter().enumerate() {
        let platform = match case.platform.as_str() {
            "darwin" => Platform::Darwin,
            "linux" => Platform::Linux,
            _ => Platform::Win32,
        };
        let what = |field: &str| format!("{field} in case {index} ({})", case.platform);
        let partial = partial_from_json(&case.partial);
        let normalized = as_reference(normalize_runtime_config(&partial, platform));
        report.check(|| what("normalized"), &normalized, &case.normalized);
        report.check(
            || what("merged"),
            &as_reference(merge_runtime_config(&case.base, &partial, platform)),
            &case.merged,
        );
        report.check(
            || what("merged onto normalized"),
            &as_reference(merge_runtime_config(&case.normalized, &partial, platform)),
            &case.merged_onto_normalized,
        );
        report.check(
            || what("diff"),
            partial_to_json(&diff_runtime_config(
                &with_usable_level(&case.base, platform),
                &with_usable_level(&case.target, platform),
                platform,
            )),
            case.diff.clone(),
        );
        let mut resolved = resolve_runtime_config(&case.base, platform);
        resolved.reasoning_level = reference_reasoning(&resolved.reasoning_level);
        report.check(
            || what("resolved"),
            ubume_json::to_string(&resolved).unwrap(),
            case.resolved.clone(),
        );
        report.check(
            || what("resolved normalized"),
            ubume_json::to_string(&resolve_runtime_config(&case.normalized, platform)).unwrap(),
            case.resolved_normalized.clone(),
        );
        let added = add_writable_root(&case.base, &case.root_arg, platform);
        report.check(|| what("added root"), &added, &case.added);
        report.check(
            || what("removed root"),
            &remove_writable_root(&case.added, &case.remove_arg, platform),
            &case.removed,
        );
        report.check(
            || what("cleared roots"),
            &clear_writable_roots(&case.base),
            &case.cleared,
        );
        let summary = build_runtime_summary(&resolved);
        let want = &case.summary;
        report.check(
            || what("summary"),
            (
                &summary.provider_label,
                &summary.model,
                &summary.reasoning_label,
                &summary.mode_label,
                &summary.sandbox_label,
                &summary.approval_label,
                &summary.network_label,
                &summary.writable_roots_label,
            ),
            (
                &want.provider_label,
                &want.model,
                &want.reasoning_label,
                &want.mode_label,
                &want.sandbox_label,
                &want.approval_label,
                &want.network_label,
                &want.writable_roots_label,
            ),
        );
        report.check(
            || what("permissions status"),
            format_permissions_status(&case.base, &resolved, &case.workspace),
            case.permissions.clone(),
        );
        report.check(
            || what("runtime status"),
            format_runtime_status(&resolved, &context_from_json(&case.context)),
            case.status.clone(),
        );
        report.check(
            || what("Codex overrides"),
            build_codex_config_overrides(&resolved),
            case.overrides.clone(),
        );
        report.check(
            || what("command path"),
            resolve_writable_root_command_path(&case.root_arg, &case.workspace, platform),
            case.command_path.clone(),
        );
    }
    report.finish(name);
}

#[test]
fn runtime_configuration_matches_the_reference_on_posix() {
    let golden: Golden = load_golden("core", "config_layers_runtime.json");
    replay("runtime configuration (posix)", &golden.posix.cases);
}

#[test]
fn runtime_configuration_matches_the_reference_on_windows() {
    let golden: Golden = load_golden("core", "config_layers_runtime.json");
    replay("runtime configuration (win32)", &golden.win32.cases);
}

// ─── The reference's own cases ───────────────────────────────────────────────

const HOST: Platform = Platform::Linux;

fn partial(json: Value) -> PartialRuntimeConfig {
    partial_from_json(&json)
}

#[test]
fn defaults_resolve_into_a_concrete_runtime_config() {
    let defaults = default_runtime_config();
    let resolved = resolve_runtime_config(&defaults, HOST);
    assert_eq!(resolved.model, defaults.model);
    assert_eq!(resolved.mode, defaults.mode);
    assert!(!resolved.plan_mode);
    assert_eq!(
        resolved.policy.approval_policy,
        ResolvedApprovalPolicy::OnRequest
    );
    assert_eq!(
        resolved.policy.sandbox_mode,
        ResolvedSandboxMode::WorkspaceWrite
    );
    assert!(!resolved.policy.network_access);
    assert_eq!(resolved.policy.service_tier, ServiceTier::Flex);
    assert_eq!(resolved.policy.personality, Personality::None);
}

#[test]
fn mode_inheritance_resolves_to_expected_policies() {
    let resolve = |mode: &str| {
        resolve_runtime_config(
            &normalize_runtime_config(&partial(ubume_json::json!({ "mode": mode })), HOST),
            HOST,
        )
    };
    let suggest = resolve("suggest");
    assert_eq!(suggest.policy.sandbox_mode, ResolvedSandboxMode::ReadOnly);
    assert_eq!(
        suggest.policy.approval_policy,
        ResolvedApprovalPolicy::OnRequest
    );
    assert_eq!(
        resolve("auto-edit").policy.sandbox_mode,
        ResolvedSandboxMode::WorkspaceWrite
    );
    assert_eq!(
        resolve("full-auto").policy.sandbox_mode,
        ResolvedSandboxMode::WorkspaceWrite
    );
}

#[test]
fn explicit_policy_overrides_beat_inherited_mode_defaults() {
    let resolved = resolve_runtime_config(
        &normalize_runtime_config(
            &partial(ubume_json::json!({
                "mode": "suggest",
                "policy": {
                    "approvalPolicy": "never",
                    "sandboxMode": "danger-full-access",
                    "networkAccess": "enabled",
                },
            })),
            HOST,
        ),
        HOST,
    );
    assert_eq!(
        resolved.policy.approval_policy,
        ResolvedApprovalPolicy::Never
    );
    assert_eq!(
        resolved.policy.sandbox_mode,
        ResolvedSandboxMode::DangerFullAccess
    );
    assert!(resolved.policy.network_access);
}

#[test]
fn writable_roots_normalize_and_dedupe() {
    let with_roots = add_writable_root(
        &add_writable_root(&default_runtime_config(), "C:/Repo", HOST),
        "C:\\Repo\\",
        HOST,
    );
    assert_eq!(with_roots.policy.writable_roots.len(), 1);
    let removed = remove_writable_root(&with_roots, "c:/repo", HOST);
    assert!(removed.policy.writable_roots.is_empty());
}

#[test]
fn writable_root_normalization_strips_redundant_trailing_separators() {
    let normalized = normalize_runtime_config(
        &partial(ubume_json::json!({
            "policy": { "writableRoots": ["C:\\Repo\\", "C:\\Repo", "C:\\Repo\\\\nested\\..\\"] },
        })),
        HOST,
    );
    assert_eq!(normalized.policy.writable_roots, ["C:\\Repo"]);
}

#[test]
fn merges_runtime_overrides_onto_a_canonical_base() {
    let merged = merge_runtime_config(
        &default_runtime_config(),
        &partial(ubume_json::json!({
            "model": "gpt-5.4-mini",
            "planMode": true,
            "policy": { "writableRoots": ["C:/Repo/extra"], "serviceTier": "fast" },
        })),
        HOST,
    );
    assert_eq!(merged.model, "gpt-5.4-mini");
    assert!(merged.plan_mode);
    assert_eq!(merged.policy.writable_roots, ["C:\\Repo\\extra"]);
    assert_eq!(merged.policy.service_tier, ServiceTier::Fast);
}

#[test]
fn diff_emits_only_fields_that_differ_from_the_base() {
    let target = normalize_runtime_config(
        &partial(ubume_json::json!({
            "model": "gpt-5.4-mini",
            "planMode": true,
            "policy": { "networkAccess": "enabled", "personality": "pragmatic" },
        })),
        HOST,
    );
    let diff = diff_runtime_config(&default_runtime_config(), &target, HOST);
    assert_eq!(
        diff,
        PartialRuntimeConfig {
            model: Some("gpt-5.4-mini".to_string()),
            plan_mode: Some(true),
            policy: Some(PartialRuntimePolicy {
                network_access: Some(NetworkAccess::Enabled),
                personality: Some(Personality::Pragmatic),
                ..PartialRuntimePolicy::default()
            }),
            ..PartialRuntimeConfig::default()
        }
    );
}

#[test]
fn builds_deterministic_codex_config_overrides() {
    let resolved = resolve_runtime_config(
        &normalize_runtime_config(
            &partial(ubume_json::json!({
                "model": "gpt-5.4-mini",
                "mode": "suggest",
                "reasoningLevel": "medium",
                "policy": {
                    "approvalPolicy": "never",
                    "sandboxMode": "workspace-write",
                    "networkAccess": "enabled",
                    "writableRoots": ["C:/Repo/extra"],
                    "serviceTier": "fast",
                    "personality": "pragmatic",
                },
            })),
            HOST,
        ),
        HOST,
    );
    let root = &resolved.policy.writable_roots[0];
    assert_eq!(
        build_codex_config_overrides(&resolved),
        [
            "model_reasoning_effort=\"medium\"".to_string(),
            "approval_policy=never".to_string(),
            "sandbox_workspace_write.network_access=true".to_string(),
            format!(
                "sandbox_workspace_write.writable_roots={}",
                ubume_json::stringify(&ubume_json::json!([root]))
            ),
            "service_tier=fast".to_string(),
            "personality=pragmatic".to_string(),
        ]
    );
}

#[test]
fn builds_runtime_summary_with_network_and_writable_root_indicators() {
    let summary = build_runtime_summary(&resolve_runtime_config(
        &normalize_runtime_config(
            &partial(ubume_json::json!({
                "policy": { "networkAccess": "enabled", "writableRoots": ["C:/Repo/extra"] },
            })),
            HOST,
        ),
        HOST,
    ));
    assert_eq!(summary.network_label, "Net: on");
    assert_eq!(summary.writable_roots_label, "Roots: 1");
}

#[test]
fn formats_permissions_status_with_configured_and_effective_policy() {
    let runtime = normalize_runtime_config(
        &partial(ubume_json::json!({
            "mode": "suggest",
            "policy": {
                "approvalPolicy": "inherit",
                "sandboxMode": "inherit",
                "networkAccess": "enabled",
                "writableRoots": ["C:/Repo/extra"],
            },
        })),
        HOST,
    );
    let status = format_permissions_status(
        &runtime,
        &resolve_runtime_config(&runtime, HOST),
        "C:\\Workspace",
    );
    assert!(status.contains("Permissions status:"));
    assert!(status.contains("Approval policy: configured Inherit; effective On request"));
    assert!(status.contains("Network access: configured Enabled; effective Enabled"));
    assert!(status.contains("Configured:"));
    assert!(status.contains("Effective:"));
}

fn default_status(context: RuntimeStatusContext) -> String {
    format_runtime_status(
        &resolve_runtime_config(&default_runtime_config(), HOST),
        &context,
    )
}

#[test]
fn formats_runtime_status_with_effective_policy_details() {
    let status = default_status(RuntimeStatusContext {
        workspace_root: "C:\\Workspace".to_string(),
        tokens_used: Some(512.0),
        project_instructions: None,
    });
    assert!(status.contains("Provider:"));
    assert!(status.contains("Plan mode: Disabled"));
    assert!(status.contains("Approval policy:"));
    assert!(status.contains("Sandbox mode:"));
    assert!(status.contains("Tokens used: ~512"));
}

#[test]
fn formats_runtime_status_with_loaded_project_instructions() {
    let status = default_status(RuntimeStatusContext {
        workspace_root: "C:\\Workspace".to_string(),
        tokens_used: None,
        project_instructions: Some(ProjectInstructionsLoadResult::Loaded {
            instructions: ProjectInstructions {
                path: "C:\\Workspace\\AGENTS.md".to_string(),
                content: "# Instructions".to_string(),
            },
        }),
    });
    assert!(status.contains("Project instructions: loaded"));
    assert!(status.contains("Source: C:\\Workspace\\AGENTS.md"));
}

#[test]
fn formats_runtime_status_with_project_instructions_error() {
    let status = default_status(RuntimeStatusContext {
        workspace_root: "C:\\Workspace".to_string(),
        tokens_used: None,
        project_instructions: Some(ProjectInstructionsLoadResult::Error {
            path: "C:\\Workspace\\AGENTS.md".to_string(),
            message: "ENOENT: file not found".to_string(),
        }),
    });
    assert!(status.contains("Project instructions: error"));
    assert!(status.contains("ENOENT"));
}

#[test]
fn formats_runtime_status_with_missing_project_instructions() {
    let status = default_status(RuntimeStatusContext {
        workspace_root: "C:\\Workspace".to_string(),
        tokens_used: None,
        project_instructions: Some(ProjectInstructionsLoadResult::Missing),
    });
    assert!(status.contains("Project instructions: none"));
}

#[test]
fn executable_paths_survive_normalize_merge_diff_and_resolve() {
    let base = normalize_runtime_config(
        &partial(ubume_json::json!({
            "codexCommandPath": " /opt/codex ",
            "antigravityCommandPath": "/opt/agy",
        })),
        HOST,
    );
    assert_eq!(base.codex_command_path.as_deref(), Some("/opt/codex"));
    let model = partial(ubume_json::json!({ "model": "gpt-x" }));
    assert_eq!(
        merge_runtime_config(&base, &model, HOST)
            .codex_command_path
            .as_deref(),
        Some("/opt/codex")
    );
    let resolved = resolve_runtime_config(&base, HOST);
    assert_eq!(resolved.codex_command_path.as_deref(), Some("/opt/codex"));
    assert_eq!(
        resolved.antigravity_command_path.as_deref(),
        Some("/opt/agy")
    );
    let other = merge_runtime_config(
        &base,
        &partial(ubume_json::json!({ "codexCommandPath": "/opt/other" })),
        HOST,
    );
    assert_eq!(
        diff_runtime_config(&base, &other, HOST),
        PartialRuntimeConfig {
            codex_command_path: Tri::Value("/opt/other".to_string()),
            ..PartialRuntimeConfig::default()
        }
    );
    // Removing a path is a change too: the patch carries a null, and applying it clears the
    // path, as the reference's `{ codexCommandPath: undefined }` does when spread.
    let without = merge_runtime_config(
        &base,
        &PartialRuntimeConfig {
            codex_command_path: Tri::Null,
            ..PartialRuntimeConfig::default()
        },
        HOST,
    );
    assert_eq!(without.codex_command_path, None);
    assert_eq!(
        without.antigravity_command_path.as_deref(),
        Some("/opt/agy")
    );
    let removal = diff_runtime_config(&base, &without, HOST);
    assert_eq!(
        removal,
        PartialRuntimeConfig {
            codex_command_path: Tri::Null,
            ..PartialRuntimeConfig::default()
        }
    );
    assert_eq!(merge_runtime_config(&base, &removal, HOST), without);
    assert_eq!(
        diff_runtime_config(&without, &base, HOST).codex_command_path,
        Tri::Value("/opt/codex".to_string())
    );
    let blank = partial(ubume_json::json!({ "codexCommandPath": "   " }));
    assert_eq!(
        normalize_runtime_config(&blank, HOST).codex_command_path,
        None
    );
}

#[test]
fn a_reasoning_level_that_is_not_a_plain_word_falls_back_to_the_default() {
    let normalize = |level: &str| {
        normalize_runtime_config(
            &PartialRuntimeConfig {
                reasoning_level: Some(level.to_string()),
                ..PartialRuntimeConfig::default()
            },
            HOST,
        )
        .reasoning_level
    };
    for good in ["high", "xhigh", "ok_1-2", " spaced "] {
        assert_eq!(normalize(good), good.trim());
    }
    for bad in ["a b", "a=b", "high\"x", "日本", "x\ny", "a.b", "[a]", ""] {
        assert_eq!(normalize(bad), DEFAULT_REASONING_LEVEL, "{bad:?}");
    }
}

#[test]
fn the_reasoning_override_is_quoted_so_it_stays_one_value() {
    let runtime = RuntimeConfig {
        reasoning_level: "high".to_string(),
        ..RuntimeConfig::default()
    };
    let resolved = resolve_runtime_config(&runtime, HOST);
    assert_eq!(
        build_codex_config_overrides(&resolved)[0],
        "model_reasoning_effort=\"high\""
    );
}
