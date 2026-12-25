//! Replays the harness tool policy against the reference
//! (`parity/core/local_harness_policy.ts`): decisions, scratch hints, display commands,
//! paths and the mutating-tool set over seeded calls and policies. Also ports the reference's
//! exact-action grant test.

use std::collections::HashSet;

use serde::Deserialize;
use ubume_core::config::runtime_config::{default_runtime_config, resolve_runtime_config};
use ubume_core::env::{Env, Platform};
use ubume_core::host::Host;
use ubume_core::provider_runtime::local_harness::bridge_policy::{
    ToolPolicyKind, action_signature, command_from, decide_tool_policy, is_mutating_tool,
    normalized_args, paths_from,
};
use ubume_core::provider_runtime::types::ProviderChatRequest;
use ubume_json::{Value, json};
use ubume_testkit::{Report, load_golden};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Case {
    tool: String,
    args: Value,
    runtime: Value,
    run_intent: Option<String>,
    approvals: Vec<String>,
    outcome: Value,
    command: String,
    paths: Vec<String>,
    mutating: bool,
}

#[derive(Deserialize)]
struct Golden {
    cases: Vec<Case>,
}

/// The reference ran with POSIX paths on macOS, from a working folder outside every root the
/// cases use (`~/` paths resolve against it).
fn host() -> Host {
    let env = Env::from_pairs(Platform::Darwin, std::iter::empty::<(String, String)>());
    Host::new(Platform::Darwin, env, "/parity/home", "/parity/project")
}

fn request(runtime: &Value, run_intent: Option<&str>) -> ProviderChatRequest {
    let mut resolved = ubume_json::to_value(&resolve_runtime_config(
        &default_runtime_config(),
        Platform::Darwin,
    ))
    .unwrap();
    resolved["planMode"] = runtime["planMode"].clone();
    for key in ["sandboxMode", "approvalPolicy", "writableRoots"] {
        resolved["policy"][key] = runtime["policy"][key].clone();
    }
    let mut value = json!({
        "prompt": "test",
        "workspaceRoot": "/workspace",
        "route": { "providerId": "local", "modelId": "test", "backendKind": "local-openai-compatible" },
        "runtime": resolved,
    });
    if let Some(intent) = run_intent {
        value["runIntent"] = json!(intent);
    }
    serde_json::from_value(value).unwrap()
}

#[test]
fn tool_policy_matches_the_reference() {
    let golden: Golden = load_golden("core", "local_harness_policy.json");
    let host = host();
    let mut report = Report::default();
    for (index, case) in golden.cases.iter().enumerate() {
        let request = request(&case.runtime, case.run_intent.as_deref());
        let args = normalized_args(&case.args);
        let approvals: HashSet<String> = case.approvals.iter().cloned().collect();
        let outcome = decide_tool_policy(&case.tool, &args, &request, &approvals, &host);
        let what = |part: &str| {
            format!(
                "case {index} {part}: {} {} {} {:?} {:?}",
                case.tool, case.args, case.runtime, case.run_intent, case.approvals
            )
        };
        report.check(
            || what("outcome"),
            json!({ "decision": outcome.decision.to_value(), "ensureScratch": outcome.ensure_scratch }),
            case.outcome.clone(),
        );
        report.check(
            || what("command"),
            command_from(&case.tool, &args),
            case.command.clone(),
        );
        report.check(|| what("paths"), paths_from(&args), case.paths.clone());
        report.check(
            || what("mutating"),
            is_mutating_tool(&case.tool),
            case.mutating,
        );
    }
    report.finish("local harness tool policy");
}

#[test]
fn an_exact_action_grant_never_allows_different_content_at_the_same_path() {
    let request = request(
        &json!({
            "planMode": false,
            "policy": { "approvalPolicy": "on-request", "sandboxMode": "workspace-write", "writableRoots": [] },
        }),
        None,
    );
    let original = normalized_args(&json!({ "path": "example.txt", "content": "approved" }));
    let approvals: HashSet<String> = [action_signature("write", &original)].into_iter().collect();
    let allowed = decide_tool_policy("write", &original, &request, &approvals, &host());
    assert_eq!(allowed.decision.kind, ToolPolicyKind::Allow);
    let changed = normalized_args(&json!({ "path": "example.txt", "content": "different" }));
    let asked = decide_tool_policy("write", &changed, &request, &approvals, &host());
    assert_eq!(asked.decision.kind, ToolPolicyKind::Ask);
}

#[test]
fn local_policy_is_fail_closed_for_unlisted_tools_untrusted_policy_plan_mode_and_outside_reads() {
    let host = host();
    let empty = HashSet::new();
    let kind = |tool: &str, args: Value, request: &ProviderChatRequest| {
        decide_tool_policy(tool, &normalized_args(&args), request, &empty, &host)
            .decision
            .kind
    };
    let mut request = request(
        &json!({
            "planMode": false,
            "policy": { "approvalPolicy": "untrusted", "sandboxMode": "workspace-write", "writableRoots": [] },
        }),
        None,
    );
    // "untrusted" must ask, not auto-allow.
    assert_eq!(
        kind("write", json!({ "path": "a.txt" }), &request),
        ToolPolicyKind::Ask
    );
    // Unlisted tools are mutating.
    assert_eq!(
        kind("subagent", json!({ "prompt": "hi" }), &request),
        ToolPolicyKind::Ask
    );
    assert_eq!(
        kind(
            "web_fetch",
            json!({ "url": "https://example.com" }),
            &request
        ),
        ToolPolicyKind::Ask
    );
    // Read-only tools: allowed inside the workspace, denied outside it.
    assert_eq!(
        kind("read", json!({ "path": "package.json" }), &request),
        ToolPolicyKind::Allow
    );
    assert_eq!(
        kind("read", json!({ "path": "/etc/passwd" }), &request),
        ToolPolicyKind::Deny
    );
    // The wider path keys are checked too.
    assert_eq!(
        kind("grep", json!({ "directory": "/etc" }), &request),
        ToolPolicyKind::Deny
    );
    assert_eq!(
        kind("write", json!({ "dest": "../x" }), &request),
        ToolPolicyKind::Deny
    );
    // Plan mode denies mutating tools even when the sandbox is workspace-write.
    request.runtime.plan_mode = true;
    assert_eq!(
        kind("bash", json!({ "command": "echo hi" }), &request),
        ToolPolicyKind::Deny
    );
    assert_eq!(
        kind("subagent", json!({ "prompt": "hi" }), &request),
        ToolPolicyKind::Deny
    );
}
