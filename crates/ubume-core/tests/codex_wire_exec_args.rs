//! Replays the `codex exec` argument builder against the reference
//! (`parity/core/codex_wire_exec_args.ts`) and ports the reference's own tests.

use serde::Deserialize;
use ubume_core::Platform;
use ubume_core::codex::codex_capabilities::CodexCliCapabilities;
use ubume_core::codex::codex_exec_args::{
    BuildCodexExecArgsOptions, CodexExecArgs, CodexLaunchStrategy, build_codex_exec_args,
};
use ubume_core::config::runtime_config::{normalize_runtime_config, resolve_runtime_config};
use ubume_core::config::runtime_types::{
    ApprovalPolicy, NetworkAccess, PartialRuntimeConfig, PartialRuntimePolicy, Personality,
    ResolvedRuntimeConfig, SandboxMode, ServiceTier,
};
use ubume_core::path::Flavor;
use ubume_core::provider_runtime::types::{ImageMediaType, ProviderImageAttachment, RunIntent};
use ubume_testkit::{BUILT_IN_REASONING, Report, load_golden};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Options {
    runtime: ResolvedRuntimeConfig,
    cwd: String,
    structured_output: Option<bool>,
    image_attachments: Option<Vec<ProviderImageAttachment>>,
    native_session_id: Option<String>,
    run_intent: Option<RunIntent>,
}

#[derive(Deserialize, Debug, PartialEq)]
struct Outcome {
    ok: bool,
    args: Option<Vec<String>>,
    error: Option<String>,
    strategy: String,
}

#[derive(Deserialize)]
struct Case {
    options: Options,
    capabilities: CodexCliCapabilities,
    result: Outcome,
}

#[derive(Deserialize)]
struct Golden {
    cwd: String,
    cases: Vec<Case>,
}

fn outcome(result: Result<CodexExecArgs, String>) -> Outcome {
    match result {
        Ok(built) => Outcome {
            ok: true,
            args: Some(built.args),
            error: None,
            strategy: built.strategy.id().to_string(),
        },
        Err(error) => Outcome {
            ok: false,
            args: None,
            error: Some(error),
            strategy: CodexLaunchStrategy::Fail.id().to_string(),
        },
    }
}

#[test]
fn argument_vectors_match_the_reference() {
    let golden: Golden = load_golden("core", "codex_wire_exec_args.json");
    let mut report = Report::default();
    for (index, case) in golden.cases.iter().enumerate() {
        let options = BuildCodexExecArgsOptions {
            runtime: &case.options.runtime,
            cwd: &case.options.cwd,
            process_cwd: &golden.cwd,
            flavor: Flavor::Posix,
            structured_output: case.options.structured_output,
            image_attachments: case.options.image_attachments.as_deref(),
            native_session_id: case.options.native_session_id.as_deref(),
            run_intent: case.options.run_intent,
        };
        let got = outcome(build_codex_exec_args(&options, &case.capabilities));
        // The reference refuses to run without a level. Ubume leaves it to Codex, and nothing
        // else may differ from a run with one.
        let refused = case.result.error.as_deref() == Some("Invalid Codex reasoning effort.");
        if options.runtime.reasoning_level.is_empty() && refused {
            let runtime = &ResolvedRuntimeConfig {
                reasoning_level: "high".to_string(),
                ..options.runtime.clone()
            };
            let options = BuildCodexExecArgsOptions { runtime, ..options };
            let with_level = outcome(build_codex_exec_args(&options, &case.capabilities));
            let without = without_level(with_level);
            report.check(|| format!("case {index} without a level"), &got, &without);
            continue;
        }
        report.check(|| format!("case {index}"), &got, &case.result);
    }
    report.finish("codex exec arguments");
}

/// What a run with the level `high` turns into when nobody chose a level.
fn without_level(mut outcome: Outcome) -> Outcome {
    if let Some(args) = &mut outcome.args {
        let level = args
            .iter()
            .position(|arg| arg == "model_reasoning_effort=\"high\"")
            .expect("the level");
        args.drain(level - 1..=level);
    }
    outcome.error = outcome.error.map(|error| {
        error.replace(
            "the selected reasoning level \"high\".",
            "Ubume's settings.",
        )
    });
    outcome
}

// ─── The reference's own tests ───────────────────────────────────────────────────────────

fn full_capabilities() -> CodexCliCapabilities {
    CodexCliCapabilities {
        ask_for_approval: true,
        sandbox: true,
        config: true,
        full_auto: true,
        image: Some(true),
        resume: None,
    }
}

fn capabilities(ask: bool, sandbox: bool, config: bool, full_auto: bool) -> CodexCliCapabilities {
    CodexCliCapabilities {
        ask_for_approval: ask,
        sandbox,
        config,
        full_auto,
        image: None,
        resume: None,
    }
}

fn runtime(
    model: &str,
    reasoning: Option<&str>,
    policy: Option<PartialRuntimePolicy>,
    platform: Platform,
) -> ResolvedRuntimeConfig {
    let partial = PartialRuntimeConfig {
        model: Some(model.to_string()),
        reasoning_level: Some(reasoning.unwrap_or(BUILT_IN_REASONING).to_string()),
        policy,
        ..PartialRuntimeConfig::default()
    };
    resolve_runtime_config(&normalize_runtime_config(&partial, platform), platform)
}

fn policy(approval: ApprovalPolicy, sandbox: SandboxMode) -> PartialRuntimePolicy {
    PartialRuntimePolicy {
        approval_policy: Some(approval),
        sandbox_mode: Some(sandbox),
        ..PartialRuntimePolicy::default()
    }
}

fn options<'a>(
    runtime: &'a ResolvedRuntimeConfig,
    cwd: &'a str,
    images: Option<&'a [ProviderImageAttachment]>,
) -> BuildCodexExecArgsOptions<'a> {
    BuildCodexExecArgsOptions {
        runtime,
        cwd,
        process_cwd: "/",
        flavor: Flavor::Posix,
        structured_output: None,
        image_attachments: images,
        native_session_id: None,
        run_intent: None,
    }
}

fn image(path: &str, name: &str, bytes: u64) -> ProviderImageAttachment {
    ProviderImageAttachment {
        path: path.to_string(),
        media_type: ImageMediaType::Png,
        name: name.to_string(),
        bytes,
    }
}

fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| item.to_string()).collect()
}

#[test]
fn adds_ordered_image_arguments_before_the_stdin_prompt_marker() {
    let runtime = runtime("gpt-5.4", None, None, Platform::Linux);
    let images = [
        image("/images/one.png", "one.png", 10),
        image("/images/two.png", "two.png", 20),
    ];
    let built = build_codex_exec_args(
        &options(&runtime, "/repo", Some(&images)),
        &full_capabilities(),
    )
    .unwrap();
    assert_eq!(
        built.args[built.args.len() - 5..],
        strings(&[
            "--image",
            "/images/one.png",
            "--image",
            "/images/two.png",
            "-"
        ])
    );
}

#[test]
fn rejects_images_when_the_installed_codex_cli_has_no_image_option() {
    let runtime = runtime("gpt-5.4", None, None, Platform::Linux);
    let images = [image("/images/one.png", "one.png", 10)];
    let mut caps = full_capabilities();
    caps.image = Some(false);
    let error =
        build_codex_exec_args(&options(&runtime, "/repo", Some(&images)), &caps).unwrap_err();
    assert!(
        error
            .to_lowercase()
            .contains("does not support image attachments")
    );
}

#[test]
fn uses_dedicated_runtime_policy_flags_when_supported() {
    let runtime = runtime(
        "gpt-5.4",
        None,
        Some(policy(ApprovalPolicy::Untrusted, SandboxMode::ReadOnly)),
        Platform::Linux,
    );
    let built =
        build_codex_exec_args(&options(&runtime, "C:/repo", None), &full_capabilities()).unwrap();
    assert_eq!(
        built,
        CodexExecArgs {
            strategy: CodexLaunchStrategy::DirectFlags,
            args: strings(&[
                "exec",
                "--experimental-json",
                "--skip-git-repo-check",
                "--cd",
                "C:/repo",
                "--model",
                "gpt-5.4",
                "--config",
                "model_reasoning_effort=\"high\"",
                "--ask-for-approval",
                "untrusted",
                "--sandbox",
                "read-only",
                "-",
            ]),
        }
    );
}

#[test]
fn falls_back_to_config_overrides_when_dedicated_policy_flags_are_unavailable() {
    let runtime = runtime(
        "gpt-5.4-mini",
        Some("medium"),
        Some(policy(
            ApprovalPolicy::OnRequest,
            SandboxMode::WorkspaceWrite,
        )),
        Platform::Linux,
    );
    let built = build_codex_exec_args(
        &options(&runtime, "C:/repo", None),
        &capabilities(false, false, true, false),
    )
    .unwrap();
    assert_eq!(
        built,
        CodexExecArgs {
            strategy: CodexLaunchStrategy::ConfigOverrides,
            args: strings(&[
                "exec",
                "--experimental-json",
                "--skip-git-repo-check",
                "--cd",
                "C:/repo",
                "--model",
                "gpt-5.4-mini",
                "--config",
                "model_reasoning_effort=\"medium\"",
                "-c",
                "approval_policy=on-request",
                "-c",
                "sandbox_mode=workspace-write",
                "-",
            ]),
        }
    );
}

#[test]
fn fails_clearly_when_the_requested_policy_cannot_be_represented_safely() {
    let runtime = runtime(
        "gpt-5.4",
        None,
        Some(policy(
            ApprovalPolicy::OnRequest,
            SandboxMode::WorkspaceWrite,
        )),
        Platform::Linux,
    );
    let error = build_codex_exec_args(
        &options(&runtime, "C:/repo", None),
        &capabilities(false, false, false, false),
    )
    .unwrap_err()
    .to_lowercase();
    assert!(error.contains("cannot safely apply the selected reasoning level"));
    assert!(error.contains("does not support --config"));
}

#[test]
fn uses_mixed_config_and_direct_flags_when_only_approval_direct_flag_is_unavailable() {
    let runtime = runtime(
        "gpt-5.4",
        Some("medium"),
        Some(policy(
            ApprovalPolicy::OnRequest,
            SandboxMode::WorkspaceWrite,
        )),
        Platform::Linux,
    );
    let built = build_codex_exec_args(
        &options(&runtime, "C:/repo", None),
        &capabilities(false, true, true, true),
    )
    .unwrap();
    assert_eq!(
        built,
        CodexExecArgs {
            strategy: CodexLaunchStrategy::ConfigOverrides,
            args: strings(&[
                "exec",
                "--experimental-json",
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
            ]),
        }
    );
}

#[test]
fn forwards_network_writable_roots_service_tier_and_personality_as_config_overrides() {
    // The reference test runs on Windows, where writable roots are normalized to backslashes.
    let runtime = runtime(
        "gpt-5.4",
        None,
        Some(PartialRuntimePolicy {
            approval_policy: Some(ApprovalPolicy::Never),
            sandbox_mode: Some(SandboxMode::WorkspaceWrite),
            network_access: Some(NetworkAccess::Enabled),
            writable_roots: Some(strings(&["C:/repo/tmp", "C:/repo/cache"])),
            service_tier: Some(ServiceTier::Fast),
            personality: Some(Personality::Pragmatic),
            ..PartialRuntimePolicy::default()
        }),
        Platform::Win32,
    );
    let built =
        build_codex_exec_args(&options(&runtime, "C:/repo", None), &full_capabilities()).unwrap();
    assert_eq!(
        built,
        CodexExecArgs {
            strategy: CodexLaunchStrategy::DirectFlags,
            args: strings(&[
                "exec",
                "--experimental-json",
                "--skip-git-repo-check",
                "--cd",
                "C:/repo",
                "--model",
                "gpt-5.4",
                "--config",
                "model_reasoning_effort=\"high\"",
                "--ask-for-approval",
                "never",
                "--sandbox",
                "workspace-write",
                "--config",
                "sandbox_workspace_write.network_access=true",
                "--config",
                r#"sandbox_workspace_write.writable_roots=["C:\\repo\\tmp","C:\\repo\\cache"]"#,
                "--config",
                "service_tier=fast",
                "--config",
                "personality=pragmatic",
                "-",
            ]),
        }
    );
}

#[test]
fn forces_read_only_sandbox_when_run_intent_is_plan_and_validates_untrusted_inputs() {
    let full_access = runtime(
        "gpt-5.4",
        None,
        Some(policy(ApprovalPolicy::Never, SandboxMode::DangerFullAccess)),
        Platform::Linux,
    );
    let mut plan_options = options(&full_access, "/repo", None);
    plan_options.run_intent = Some(RunIntent::Plan);
    let plan = build_codex_exec_args(&plan_options, &full_capabilities()).unwrap();
    assert!(plan.args.iter().any(|arg| arg == "read-only"));
    assert!(!plan.args.iter().any(|arg| arg == "danger-full-access"));
    assert!(
        plan.args
            .windows(2)
            .any(|pair| pair == ["--ask-for-approval", "untrusted"])
    );

    // Without the plan intent the same runtime keeps its full access.
    let normal = build_codex_exec_args(&options(&full_access, "/repo", None), &full_capabilities());
    assert!(
        normal
            .unwrap()
            .args
            .iter()
            .any(|arg| arg == "danger-full-access")
    );

    // The resume path is forced as well.
    let mut resume = options(&full_access, "/repo", None);
    resume.run_intent = Some(RunIntent::Plan);
    resume.native_session_id = Some("019d4984-90c0-7402-80c9-3d55a8e0373f");
    let mut caps = full_capabilities();
    caps.resume = Some(
        ubume_core::codex::codex_capabilities::CodexResumeCapabilities {
            json_flag: ubume_core::codex::codex_capabilities::CodexJsonFlag::Json,
            image: true,
            skip_git: true,
        },
    );
    let resumed = build_codex_exec_args(&resume, &caps).unwrap();
    assert!(
        resumed
            .args
            .iter()
            .any(|arg| arg == "sandbox_mode=\"read-only\"")
    );
    assert!(
        resumed
            .args
            .iter()
            .any(|arg| arg == "approval_policy=\"untrusted\"")
    );

    let bad_model = runtime("--malicious", None, None, Platform::Linux);
    let error = build_codex_exec_args(&options(&bad_model, "/repo", None), &full_capabilities())
        .unwrap_err();
    assert_eq!(error, "Invalid Codex model identifier.");

    let mut bad_reasoning = runtime("gpt-5.4", None, None, Platform::Linux);
    bad_reasoning.reasoning_level = "high\nfoo".to_string();
    let error = build_codex_exec_args(
        &options(&bad_reasoning, "/repo", None),
        &full_capabilities(),
    )
    .unwrap_err();
    assert_eq!(error, "Invalid Codex reasoning effort.");

    let base = runtime("gpt-5.4", None, None, Platform::Linux);
    let images = [image("bad\0img.png", "bad.png", 10)];
    let error = build_codex_exec_args(
        &options(&base, "/repo", Some(&images)),
        &full_capabilities(),
    )
    .unwrap_err();
    assert_eq!(error, "Invalid image attachment path.");

    for cwd in ["/repo\nx", "/repo\rx", "/repo\0x", ""] {
        let error =
            build_codex_exec_args(&options(&base, cwd, None), &full_capabilities()).unwrap_err();
        assert_eq!(
            error,
            "Invalid workspace directory path (contains control characters)."
        );
    }
}

#[test]
fn relative_image_paths_are_resolved_against_the_workspace() {
    let base = runtime("gpt-5.4", None, None, Platform::Linux);
    let images = [
        image("shots/a.png", "a.png", 1),
        image("/abs/b.png", "b.png", 1),
    ];
    let built = build_codex_exec_args(
        &options(&base, "/repo", Some(&images)),
        &full_capabilities(),
    )
    .unwrap();
    assert!(
        built
            .args
            .windows(2)
            .any(|pair| pair == ["--image", "/repo/shots/a.png"])
    );
    assert!(
        built
            .args
            .windows(2)
            .any(|pair| pair == ["--image", "/abs/b.png"])
    );
}
