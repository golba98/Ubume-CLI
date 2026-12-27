//! The cases of the reference's own tests for the run gates and the run preparation, ported
//! one by one: `promptGates.test.ts` and `promptRunPrep.test.ts`.

use std::cell::RefCell;
use std::rc::Rc;

use ubume_cli::app::run::prompt_gates::{
    CodexAuthInput, RouteReadyInput, check_codex_auth, check_image_support, check_route_ready,
    check_workspace_boundary, sanitize_prompts,
};
use ubume_cli::app::run::prompt_run_prep::{
    PromptRunLifecycle, RunIntent, choose_final_response, finish_after_live_flush,
    format_codex_auth_failure, prepare_prompt_run, select_provider_history,
};
use ubume_core::codex::codex_auth::{CodexAuthProbeResult, CodexAuthState};
use ubume_core::codex::codex_prompt::build_plan_execution_prompt;
use ubume_core::config::runtime_config::default_runtime_config;
use ubume_core::config::runtime_types::{
    ResolvedSandboxMode, RuntimeConfig, RuntimePolicyConfig, SandboxMode,
};
use ubume_core::config::settings::Mode;
use ubume_core::env::{Env, Platform};
use ubume_core::host::Host;
use ubume_core::provider_launcher::types::{ProviderConfig, ProviderId, ProviderWorkspaceConfig};
use ubume_core::provider_runtime::types::{ProviderBackendKind, ProviderRoute};
use ubume_core::session::types::ResponsePresentation;
use ubume_core::workspace::conversation_store::ConversationRecord;
use ubume_json::from_str;

mod app_support;
use app_support::{app, host, run_app};

fn route(provider_id: ProviderId) -> ProviderRoute {
    ProviderRoute {
        provider_id,
        model_id: "m".to_string(),
        backend_kind: ProviderBackendKind::CodexCliAuth,
        reasoning: None,
        local_backend: None,
    }
}

fn ready() -> RouteReadyInput<'static> {
    RouteReadyInput {
        route_choice_required: None,
        pending_provider_id: None,
        active_provider_id: ProviderId::Google,
        model_id: "gemini-x",
        retry_delay_ms: 0.0,
        model_unavailable: false,
    }
}

#[test]
fn a_ready_route_passes() {
    assert_eq!(check_route_ready(&ready()), None);
}

#[test]
fn route_gates_report_in_priority_order() {
    let title = |input: RouteReadyInput<'_>| check_route_ready(&input).map(|found| found.title);
    assert_eq!(
        title(RouteReadyInput {
            route_choice_required: Some("Pick one"),
            model_unavailable: true,
            ..ready()
        })
        .as_deref(),
        Some("Select a route first")
    );
    assert_eq!(
        title(RouteReadyInput {
            pending_provider_id: Some(ProviderId::Anthropic),
            retry_delay_ms: 5.0,
            ..ready()
        })
        .as_deref(),
        Some("Choose a model")
    );
    // A pending provider that is already active does not block.
    assert_eq!(
        check_route_ready(&RouteReadyInput {
            pending_provider_id: Some(ProviderId::Google),
            ..ready()
        }),
        None
    );
    let retry = check_route_ready(&RouteReadyInput {
        retry_delay_ms: 1500.0,
        model_unavailable: true,
        ..ready()
    })
    .expect("a rejection");
    assert!(
        retry.message.contains("Retry in 2 seconds"),
        "{}",
        retry.message
    );
    let unavailable = check_route_ready(&RouteReadyInput {
        model_unavailable: true,
        ..ready()
    })
    .expect("a rejection");
    assert_eq!(unavailable.title, "Model unavailable");
    assert!(unavailable.message.contains("gemini-x"));
}

#[test]
fn prompts_that_are_only_control_characters_are_blocked() {
    let prompts = sanitize_prompts("  hi ", "hi there ").expect("sanitized");
    assert_eq!(prompts.safe_display_prompt, "hi");
    assert_eq!(prompts.safe_provider_prompt, "hi there");
    let blocked = sanitize_prompts("\u{7}", "hello").expect_err("blocked");
    assert_eq!(blocked.title, "Prompt blocked");
}

#[test]
fn codexa_is_exempt_from_the_workspace_boundary() {
    let sandbox = ubume_testkit::IsolatedEnv::new();
    let host = host(&sandbox);
    let prompt = "Write a file to /etc/ubume-test.conf";
    let rejection = check_workspace_boundary(prompt, "/tmp/ws", &[], ProviderId::Openai, &host);
    if let Some(rejection) = rejection {
        assert_eq!(rejection.title, "Workspace boundary");
    }
    assert_eq!(
        check_workspace_boundary(prompt, "/tmp/ws", &[], ProviderId::CodexaNative, &host),
        None
    );
}

fn vision_provider() -> ProviderConfig {
    from_str(
        r#"{"id":"local","displayName":"Local","currentModel":"m",
        "capabilityProfile":{"providerId":"local","modelId":"m","family":null,"maxOutputTokens":null,
        "supportsStreaming":null,"supportsToolCalls":null,"supportsSystemPrompt":null,
        "supportsVision":true,"source":"api","confidence":"verified"},
        "backendType":"local-openai-compatible","routeMode":"in-ubume","enabled":true,
        "statusLabel":"","launchCommand":null,"isDefault":false,"isActiveRoute":false,
        "routeUnavailableReason":null}"#,
    )
    .expect("a provider")
}

#[test]
fn images_are_accepted_only_by_openai_and_vision_enabled_local_models() {
    let vision = vision_provider();
    // No images, no check.
    assert_eq!(
        check_image_support(&route(ProviderId::Google), None, 0),
        None
    );
    assert_eq!(
        check_image_support(&route(ProviderId::Openai), None, 1),
        None
    );
    assert_eq!(
        check_image_support(&route(ProviderId::Local), Some(&vision), 1),
        None
    );
    let local = check_image_support(&route(ProviderId::Local), None, 1).expect("a rejection");
    assert!(local.message.contains("supports_vision"));
    assert_eq!(
        check_image_support(&route(ProviderId::Anthropic), None, 2)
            .expect("a rejection")
            .title,
        "Image not supported"
    );
}

fn status(state: CodexAuthState) -> CodexAuthProbeResult {
    CodexAuthProbeResult {
        state,
        checked_at: 1.0,
        raw_summary: String::new(),
        recommended_action: String::new(),
    }
}

#[test]
fn only_the_real_codex_subprocess_route_is_gated_on_login() {
    let signed_out = status(CodexAuthState::Unauthenticated);
    let gate = check_codex_auth(&CodexAuthInput {
        has_provider_override: false,
        provider_id: ProviderId::Openai,
        backend: "codex-subprocess",
        auth_status: &signed_out,
    });
    assert_eq!(
        gate.rejection.expect("a rejection").title,
        "Authentication required"
    );
    for (has_provider_override, provider_id) in
        [(true, ProviderId::Openai), (false, ProviderId::Google)]
    {
        let gate = check_codex_auth(&CodexAuthInput {
            has_provider_override,
            provider_id,
            backend: "codex-subprocess",
            auth_status: &signed_out,
        });
        assert_eq!((gate.rejection, gate.warning), (None, None));
    }
}

#[test]
fn an_unknown_login_state_after_a_probe_warns_but_still_runs() {
    let unknown = status(CodexAuthState::Unknown);
    let gate = check_codex_auth(&CodexAuthInput {
        has_provider_override: false,
        provider_id: ProviderId::Openai,
        backend: "codex-subprocess",
        auth_status: &unknown,
    });
    assert_eq!(gate.rejection, None);
    assert!(gate.warning.expect("a warning").contains("codex login"));
}

const INSTAGRAM_PLAN: &str = "## Steps\n1. Implement `fetch_media()` in `bot.py` calling `GET /{ig-user-id}/media?fields=id,media_type,timestamp`.\n## Assumptions\n- The existing `venv/` was created on Windows with the MSYS2 interpreter at C:\\msys2.org\\mingw64\\bin, so it cannot be reused on Linux.";

const RUNNABLE: [ProviderId; 6] = [
    ProviderId::Openai,
    ProviderId::Anthropic,
    ProviderId::Google,
    ProviderId::Mistral,
    ProviderId::Local,
    ProviderId::CodexaCupy,
];

/// The two workspaces of the reference's fixtures, each with a host whose path rules fit it.
fn workspace_fixtures() -> Vec<(&'static str, &'static str, Host)> {
    let unix = Host::new(
        Platform::Linux,
        Env::new(Platform::Linux),
        "/home/user",
        "/home/user/insta_bot",
    );
    let windows = Host::new(
        Platform::Win32,
        Env::new(Platform::Win32),
        "C:\\Users\\Example",
        "C:\\Users\\Example\\insta_bot",
    );
    vec![
        (
            "/home/user/insta_bot",
            "Create /etc/cron.d/insta_bot.",
            unix,
        ),
        (
            "C:\\Users\\Example\\insta_bot",
            "Create C:\\Windows\\System32\\insta_bot.cfg.",
            windows,
        ),
    ]
}

#[test]
fn an_approved_plan_with_ordinary_documentation_passes_preflight_for_every_provider() {
    for (root, _, host) in workspace_fixtures() {
        let prompt =
            build_plan_execution_prompt("Build an Instagram media fetcher.", INSTAGRAM_PLAN, &[]);
        for provider in RUNNABLE {
            assert_eq!(
                check_workspace_boundary(&prompt, root, &[], provider, &host),
                None,
                "{provider:?}"
            );
        }
    }
}

#[test]
fn an_approved_plan_with_a_genuine_external_write_target_is_blocked_for_every_provider() {
    for (root, external, host) in workspace_fixtures() {
        let plan = format!("{INSTAGRAM_PLAN}\n2. {external}");
        let prompt = build_plan_execution_prompt("Build an Instagram media fetcher.", &plan, &[]);
        for provider in RUNNABLE {
            let rejection = check_workspace_boundary(&prompt, root, &[], provider, &host);
            assert_eq!(
                rejection.map(|found| found.title).as_deref(),
                Some("Workspace boundary"),
                "{provider:?} {root}"
            );
        }
    }
}

fn config(mode: Mode) -> RuntimeConfig {
    RuntimeConfig {
        mode,
        ..default_runtime_config()
    }
}

#[test]
fn codexa_stays_conversational_even_with_editing_mode_and_a_cleanup_looking_prompt() {
    let route = ProviderRoute {
        provider_id: ProviderId::CodexaNative,
        model_id: "codexa-934m-balanced".to_string(),
        backend_kind: ProviderBackendKind::CodexaNativePytorch,
        reasoning: None,
        local_backend: None,
    };
    let result = prepare_prompt_run(
        &config(Mode::AutoEdit),
        &PromptRunLifecycle::default(),
        "Delete generated temporary files and implement the plan",
        &route,
        &ProviderWorkspaceConfig::default(),
        Platform::Linux,
    );
    assert_eq!(result.effective_mode, Mode::Suggest);
    assert!(!result.execution_mode_decision.auto_upgraded);
    assert!(!result.fast_cleanup_run);
}

#[test]
fn choose_final_response_drops_a_response_the_stream_already_showed() {
    assert_eq!(
        choose_final_response(
            "Hello  world",
            "Hello world",
            "",
            Some(ResponsePresentation::Assistant)
        ),
        None
    );
    // A streamed prefix covering more than 80% of the final answer counts as shown.
    assert_eq!(
        choose_final_response(
            "abcdefghi",
            "abcdefghij",
            "",
            Some(ResponsePresentation::Assistant)
        ),
        None
    );
}

#[test]
fn choose_final_response_keeps_a_response_the_stream_did_not_fully_show() {
    let assistant = Some(ResponsePresentation::Assistant);
    assert_eq!(
        choose_final_response("", "final", "", assistant).as_deref(),
        Some("final")
    );
    assert_eq!(
        choose_final_response("ab", "abcdefghij", "", assistant).as_deref(),
        Some("abcdefghij")
    );
    assert_eq!(
        choose_final_response("other", "final", "", assistant).as_deref(),
        Some("final")
    );
}

#[test]
fn choose_final_response_prefers_captured_plan_sections_for_plan_presentation() {
    let plan = Some(ResponsePresentation::Plan);
    assert_eq!(
        choose_final_response("x", "full", "## Plan", plan).as_deref(),
        Some("## Plan")
    );
    assert_eq!(
        choose_final_response("x", "full", "   ", plan).as_deref(),
        Some("full")
    );
}

#[test]
fn format_codex_auth_failure_adds_login_recovery_only_for_auth_failures() {
    assert_eq!(format_codex_auth_failure("boom", false), "boom");
    let formatted = format_codex_auth_failure("expired", true);
    assert!(formatted.contains("codex login"));
    assert!(formatted.ends_with("Raw error: expired"));
}

fn conversation() -> ConversationRecord {
    from_str(
        r#"{"metadata":{"version":1,"id":"chat_a","title":"t","createdAt":"2026-01-01T00:00:00.000Z",
        "updatedAt":"2026-01-01T00:00:00.000Z","providerId":null,"modelId":"m","backendKind":null,
        "messageCount":2},
        "messages":[{"role":"user","content":"hi","createdAt":1},
        {"role":"assistant","content":"hello","createdAt":2}]}"#,
    )
    .expect("a conversation")
}

#[test]
fn select_provider_history_keeps_the_full_history_for_providers_that_compact_their_own_window() {
    let conversation = conversation();
    for provider in [
        ProviderId::Local,
        ProviderId::Mistral,
        ProviderId::CodexaNative,
    ] {
        let history = select_provider_history(Some(&conversation), &route(provider), None);
        assert_eq!(history.len(), 2, "{provider:?}");
    }
    assert!(select_provider_history(None, &route(ProviderId::Openai), None).is_empty());
}

#[test]
fn finish_after_live_flush_defers_only_after_a_live_flush() {
    let sandbox = ubume_testkit::IsolatedEnv::new();
    let host = host(&sandbox);
    let mut app = app(&host, &[]);
    let order = Rc::new(RefCell::new(Vec::<&str>::new()));
    let seen = Rc::clone(&order);
    run_app(&mut app, move |app, cx| {
        let sync = Rc::clone(&seen);
        finish_after_live_flush(app, cx, false, move |_, _| sync.borrow_mut().push("sync"));
        let deferred = Rc::clone(&seen);
        finish_after_live_flush(app, cx, true, move |_, _| {
            deferred.borrow_mut().push("deferred")
        });
        seen.borrow_mut().push("after-call");
    });
    assert_eq!(*order.borrow(), ["sync", "after-call", "deferred"]);
}

#[test]
fn the_per_turn_runtime_keeps_the_configured_codex_executable() {
    let route = ProviderRoute {
        provider_id: ProviderId::Openai,
        model_id: "gpt-test".to_string(),
        backend_kind: ProviderBackendKind::CodexCliAuth,
        reasoning: None,
        local_backend: None,
    };
    let workspace: ProviderWorkspaceConfig =
        from_str(r#"{"providers":{"openai":{"codexCommandPath":"/opt/workspace/codex"}}}"#)
            .expect("a configuration");
    let lifecycle = PromptRunLifecycle::default();
    // providers.json override (interactive provider route config).
    let from_workspace = prepare_prompt_run(
        &default_runtime_config(),
        &lifecycle,
        "hello",
        &route,
        &workspace,
        Platform::Linux,
    );
    assert_eq!(
        from_workspace
            .runtime_for_turn
            .codex_command_path
            .as_deref(),
        Some("/opt/workspace/codex")
    );
    // Layered TOML value carried on the runtime config, when providers.json has none.
    let toml = RuntimeConfig {
        codex_command_path: Some("/opt/toml/codex".to_string()),
        ..default_runtime_config()
    };
    let from_toml = prepare_prompt_run(
        &toml,
        &lifecycle,
        "hello",
        &route,
        &ProviderWorkspaceConfig::default(),
        Platform::Linux,
    );
    assert_eq!(
        from_toml.runtime_for_turn.codex_command_path.as_deref(),
        Some("/opt/toml/codex")
    );
    // The cleanup fast path re-resolves the runtime and must keep it too.
    let cleanup_config = RuntimeConfig {
        mode: Mode::AutoEdit,
        reasoning_level: "high".to_string(),
        ..default_runtime_config()
    };
    let cleanup = prepare_prompt_run(
        &cleanup_config,
        &lifecycle,
        "Delete generated temporary files",
        &route,
        &workspace,
        Platform::Linux,
    );
    assert!(cleanup.fast_cleanup_run);
    // What the footer shows is what is sent.
    assert_eq!(cleanup.runtime_for_turn.reasoning_level, "high");
    assert_eq!(
        cleanup.runtime_for_turn.codex_command_path.as_deref(),
        Some("/opt/workspace/codex")
    );

    // Plan mode prepares a read-only sandbox, whatever the configuration says.
    let planned = prepare_prompt_run(
        &RuntimeConfig {
            mode: Mode::FullAuto,
            plan_mode: true,
            policy: RuntimePolicyConfig {
                sandbox_mode: SandboxMode::DangerFullAccess,
                ..default_runtime_config().policy
            },
            ..default_runtime_config()
        },
        &lifecycle,
        "Implement a script",
        &route,
        &ProviderWorkspaceConfig::default(),
        Platform::Linux,
    );
    assert_eq!(
        planned.runtime_for_turn.policy.sandbox_mode,
        ResolvedSandboxMode::ReadOnly
    );

    // Except for the approved execution of the plan.
    let approved = prepare_prompt_run(
        &RuntimeConfig {
            mode: Mode::AutoEdit,
            plan_mode: true,
            policy: RuntimePolicyConfig {
                sandbox_mode: SandboxMode::WorkspaceWrite,
                ..default_runtime_config().policy
            },
            ..default_runtime_config()
        },
        &PromptRunLifecycle {
            run_intent: RunIntent::ApprovedExecution,
            ..PromptRunLifecycle::default()
        },
        "Implement the approved plan",
        &route,
        &ProviderWorkspaceConfig::default(),
        Platform::Linux,
    );
    assert_eq!(
        approved.runtime_for_turn.policy.sandbox_mode,
        ResolvedSandboxMode::WorkspaceWrite
    );
}
