//! Replays Codex prompt assembly and the response heuristics against the reference
//! (`parity/core/codex_wire_prompt.ts`) and ports the reference's own tests.

use serde::Deserialize;
use ubume_core::codex::codex_prompt::{
    ExecutionModeDecision, HollowResponseKind, HollowResponseResult, PlanningPromptParams,
    PromptRuntime, PromptRuntimePolicy, build_codex_prompt, build_plan_execution_prompt,
    build_planning_prompt, detect_hollow_response, format_hollow_response,
    get_blocked_cleanup_failure, is_clearly_safe_generated_cleanup_request,
    prompt_has_write_intent, resolve_execution_mode,
};
use ubume_core::config::runtime_types::{
    Personality, ResolvedApprovalPolicy, ResolvedRuntimeConfig, ResolvedRuntimePolicy,
    ResolvedSandboxMode, ServiceTier,
};
use ubume_core::config::settings::Mode;
use ubume_core::session::plan_flow::PlanFeedbackRequest;
use ubume_core::session::types::RunToolActivity;
use ubume_core::workspace::project_instructions::ProjectInstructions;
use ubume_testkit::{Report, load_golden};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Hollow {
    is_hollow: bool,
    kind: String,
    reason: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Heuristic {
    prompt: String,
    response: String,
    write_intent: bool,
    safe_cleanup: bool,
    hollow: Hollow,
    raw: Option<String>,
    verbose: Option<bool>,
    formatted: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Decision {
    mode: Mode,
    auto_upgraded: bool,
}

#[derive(Deserialize)]
struct Upgrade {
    mode: Mode,
    prompt: String,
    decision: Decision,
}

#[derive(Deserialize)]
struct Cleanup {
    activity: RunToolActivity,
    failure: Option<String>,
}

#[derive(Deserialize)]
struct Heuristics {
    heuristics: Vec<Heuristic>,
    upgrades: Vec<Upgrade>,
    cleanups: Vec<Cleanup>,
}

#[test]
fn heuristics_match_the_reference() {
    let golden: Heuristics = load_golden("core", "codex_wire_prompt_heuristics.json");
    let mut report = Report::default();
    for (index, case) in golden.heuristics.iter().enumerate() {
        let what = || format!("heuristic {index}: {:?} / {:?}", case.prompt, case.response);
        report.check(
            what,
            prompt_has_write_intent(&case.prompt),
            case.write_intent,
        );
        report.check(
            what,
            is_clearly_safe_generated_cleanup_request(&case.prompt),
            case.safe_cleanup,
        );
        let hollow = detect_hollow_response(&case.prompt, &case.response);
        report.check(
            what,
            (hollow.is_hollow, hollow.kind.id(), hollow.reason.as_str()),
            (
                case.hollow.is_hollow,
                case.hollow.kind.as_str(),
                case.hollow.reason.as_str(),
            ),
        );
        report.check(
            what,
            format_hollow_response(&hollow, case.raw.as_deref(), case.verbose.unwrap_or(false)),
            case.formatted.clone(),
        );
    }
    for (index, case) in golden.upgrades.iter().enumerate() {
        report.check(
            || format!("upgrade {index}: {:?} {:?}", case.mode, case.prompt),
            resolve_execution_mode(case.mode, &case.prompt),
            ExecutionModeDecision {
                mode: case.decision.mode,
                auto_upgraded: case.decision.auto_upgraded,
            },
        );
    }
    for (index, case) in golden.cleanups.iter().enumerate() {
        report.check(
            || format!("cleanup {index}: {:?}", case.activity),
            get_blocked_cleanup_failure(&case.activity),
            case.failure.clone(),
        );
    }
    report.finish("codex prompt heuristics");
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RuntimePolicy {
    approval_policy: Option<String>,
    sandbox_mode: String,
    plan_mode: Option<bool>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BuildRuntime {
    kind: String,
    mode: Mode,
    policy: Option<RuntimePolicy>,
    plan_mode: Option<bool>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BuildOptions {
    project_instructions: Option<ProjectInstructions>,
}

#[derive(Deserialize)]
struct Build {
    prompt: String,
    runtime: BuildRuntime,
    options: Option<BuildOptions>,
    result: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PlanningParams {
    task: String,
    constraints: Option<Vec<String>>,
    current_plan: Option<String>,
    pending_feedback: Option<PlanFeedbackRequest>,
}

#[derive(Deserialize)]
struct Planning {
    params: PlanningParams,
    result: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExecutionParams {
    task: String,
    approved_plan: String,
    constraints: Option<Vec<String>>,
}

#[derive(Deserialize)]
struct Execution {
    params: ExecutionParams,
    result: String,
}

#[derive(Deserialize)]
struct Builds {
    builds: Vec<Build>,
    planning: Vec<Planning>,
    executions: Vec<Execution>,
}

fn resolved(mode: Mode, plan_mode: bool, sandbox: &str) -> ResolvedRuntimeConfig {
    ResolvedRuntimeConfig {
        provider: "codex-subprocess".into(),
        model: "gpt-5.4".into(),
        mode,
        plan_mode,
        antigravity_command_path: None,
        codex_command_path: None,
        reasoning_level: "high".into(),
        policy: ResolvedRuntimePolicy {
            approval_policy: ResolvedApprovalPolicy::OnRequest,
            sandbox_mode: ResolvedSandboxMode::from_id(sandbox).expect("a known sandbox mode"),
            network_access: false,
            writable_roots: Vec::new(),
            service_tier: ServiceTier::Flex,
            personality: Personality::None,
            allow_external_file_import: true,
            attachment_dir: "attachments".into(),
        },
    }
}

#[test]
fn prompts_match_the_reference() {
    let golden: Builds = load_golden("core", "codex_wire_prompt_build.json");
    let mut report = Report::default();
    for (index, case) in golden.builds.iter().enumerate() {
        let instructions = case
            .options
            .as_ref()
            .and_then(|options| options.project_instructions.as_ref());
        let got = if case.runtime.kind == "runtime" {
            let policy = case.runtime.policy.as_ref().expect("a runtime policy");
            let config = resolved(
                case.runtime.mode,
                case.runtime.plan_mode.unwrap_or(false),
                &policy.sandbox_mode,
            );
            build_codex_prompt(&case.prompt, PromptRuntime::Resolved(&config), instructions)
        } else {
            let policy = case
                .runtime
                .policy
                .as_ref()
                .map(|policy| PromptRuntimePolicy {
                    approval_policy: policy.approval_policy.as_deref().unwrap_or(""),
                    sandbox_mode: &policy.sandbox_mode,
                    plan_mode: policy.plan_mode,
                });
            build_codex_prompt(
                &case.prompt,
                PromptRuntime::Mode {
                    mode: case.runtime.mode,
                    policy,
                },
                instructions,
            )
        };
        report.check(
            || format!("build {index}: {:?}", case.prompt),
            got,
            case.result.clone(),
        );
    }
    for (index, case) in golden.planning.iter().enumerate() {
        let constraints = case.params.constraints.clone().unwrap_or_default();
        let got = build_planning_prompt(&PlanningPromptParams {
            task: &case.params.task,
            constraints: &constraints,
            current_plan: case.params.current_plan.as_deref(),
            pending_feedback: case.params.pending_feedback.as_ref(),
        });
        report.check(|| format!("planning {index}"), got, case.result.clone());
    }
    for (index, case) in golden.executions.iter().enumerate() {
        let constraints = case.params.constraints.clone().unwrap_or_default();
        let got = build_plan_execution_prompt(
            &case.params.task,
            &case.params.approved_plan,
            &constraints,
        );
        report.check(|| format!("execution {index}"), got, case.result.clone());
    }
    report.finish("codex prompts");
}

// ─── The reference's own tests ───────────────────────────────────────────────────────────

const READ_ONLY: PromptRuntimePolicy<'static> = PromptRuntimePolicy {
    approval_policy: "untrusted",
    sandbox_mode: "read-only",
    plan_mode: None,
};

const WRITE: PromptRuntimePolicy<'static> = PromptRuntimePolicy {
    approval_policy: "on-request",
    sandbox_mode: "workspace-write",
    plan_mode: None,
};

fn with_plan(policy: PromptRuntimePolicy<'static>) -> PromptRuntimePolicy<'static> {
    PromptRuntimePolicy {
        plan_mode: Some(true),
        ..policy
    }
}

fn build(prompt: &str, mode: Mode, policy: PromptRuntimePolicy<'static>) -> String {
    build_codex_prompt(
        prompt,
        PromptRuntime::Mode {
            mode,
            policy: Some(policy),
        },
        None,
    )
}

fn has(text: &str, needle: &str) -> bool {
    text.to_lowercase().contains(&needle.to_lowercase())
}

#[test]
fn detects_write_intent_for_build_requests() {
    assert!(prompt_has_write_intent(
        "Create a weather app script with tests"
    ));
}

#[test]
fn does_not_force_write_mode_for_general_questions() {
    assert!(!prompt_has_write_intent("Explain how array sorting works"));
}

#[test]
fn detects_write_intent_for_generated_cleanup_requests() {
    assert!(prompt_has_write_intent(
        "Delete only clearly safe generated files and folders"
    ));
}

#[test]
fn detects_narrow_generated_cleanup_requests() {
    assert!(is_clearly_safe_generated_cleanup_request(
        "Delete only clearly safe generated files and folders"
    ));
    assert!(is_clearly_safe_generated_cleanup_request(
        "Prune build artifacts and caches"
    ));
}

#[test]
fn does_not_fast_path_broad_destructive_cleanup_requests() {
    assert!(!is_clearly_safe_generated_cleanup_request(
        "delete everything"
    ));
    assert!(!is_clearly_safe_generated_cleanup_request(
        "remove all files"
    ));
    assert!(!is_clearly_safe_generated_cleanup_request(
        "wipe the workspace"
    ));
}

#[test]
fn does_not_auto_upgrade_suggest_mode_for_editing_prompts() {
    assert_eq!(
        resolve_execution_mode(Mode::Suggest, "Create a new CLI script and tests"),
        ExecutionModeDecision {
            mode: Mode::Suggest,
            auto_upgraded: false
        }
    );
}

#[test]
fn does_not_auto_upgrade_suggest_mode_for_generated_cleanup_prompts() {
    assert_eq!(
        resolve_execution_mode(
            Mode::Suggest,
            "Delete only clearly safe generated files and folders"
        ),
        ExecutionModeDecision {
            mode: Mode::Suggest,
            auto_upgraded: false
        }
    );
}

#[test]
fn keeps_explicit_full_auto_mode_unchanged() {
    assert_eq!(
        resolve_execution_mode(Mode::FullAuto, "Create a new CLI script and tests"),
        ExecutionModeDecision {
            mode: Mode::FullAuto,
            auto_upgraded: false
        }
    );
}

#[test]
fn read_only_runtime_policy_overrides_write_capable_modes() {
    let prompt = build(
        "Create a weather app script with tests",
        Mode::AutoEdit,
        READ_ONLY,
    );
    assert!(has(&prompt, "runtime permissions are read-only"));
    assert!(!has(&prompt, "write access"));
    assert!(!has(&prompt, "create or update files directly"));
}

#[test]
fn suggest_mode_stays_advisory_even_with_write_capable_permissions() {
    let prompt = build("Explain this code", Mode::Suggest, WRITE);
    assert!(has(&prompt, "permissions allow workspace edits"));
    assert!(has(&prompt, "still in suggest mode"));
    assert!(has(&prompt, "without making file changes"));
}

#[test]
fn plan_mode_injects_plan_first_instructions_without_changing_suggest_semantics() {
    let prompt = build("Explain this code", Mode::Suggest, with_plan(WRITE));
    assert!(has(&prompt, "Planning mode is enabled for this session"));
    assert!(has(&prompt, "Start by giving a concise, repo-aware plan"));
    assert!(has(
        &prompt,
        "continue the task normally under the current mode and runtime permissions"
    ));
    assert!(has(&prompt, "still in suggest mode"));
    assert!(has(&prompt, "without making file changes"));
}

#[test]
fn builds_a_write_enabled_codex_prompt_for_auto_edit_when_permissions_allow_it() {
    let prompt = build(
        "Create a weather app script with tests",
        Mode::AutoEdit,
        WRITE,
    );
    for needle in [
        "write access",
        "create or update files directly",
        "best-effort continuation",
        "make the most reasonable assumption",
        "[QUESTION]:",
        "do not reply with generic readiness",
        "Task:",
    ] {
        assert!(has(&prompt, needle), "{needle}");
    }
}

#[test]
fn codex_prompts_include_terminal_native_final_answer_guidance() {
    let prompt = build("Explain this repo", Mode::Suggest, WRITE);
    for needle in [
        "Final answer style for this terminal UI",
        "short relative paths such as src/App.tsx",
        "Do not include absolute local paths like C:/Users",
        "avoid web-style local Markdown links",
        "Answer simple questions simply",
    ] {
        assert!(has(&prompt, needle), "{needle}");
    }
}

#[test]
fn injects_project_instructions_before_the_task() {
    let instructions = ProjectInstructions {
        path: "/workspace/AGENTS.md".into(),
        content: "Prefer small, focused changes.".into(),
    };
    let prompt = build_codex_prompt(
        "Explain this repo",
        PromptRuntime::Mode {
            mode: Mode::Suggest,
            policy: Some(WRITE),
        },
        Some(&instructions),
    );
    assert!(has(&prompt, "Project instructions:"));
    assert!(has(&prompt, "Loaded from: /workspace/AGENTS.md"));
    assert!(has(&prompt, "Prefer small, focused changes."));
    assert!(prompt.find("Project instructions:").unwrap() < prompt.find("Task:").unwrap());
}

#[test]
fn adds_fast_generated_cleanup_safety_instructions_for_write_enabled_cleanup_prompts() {
    let prompt = build(
        "Delete only clearly safe generated files and folders",
        Mode::AutoEdit,
        WRITE,
    );
    for needle in [
        "Fast generated-file cleanup guidance",
        "shallow workspace inspection",
        "generated artifacts",
        "Attempt each safe cleanup target once",
        "stop immediately and report the blocked path and cause",
        "Do not retry, force-delete",
        "Do not do branch, bootstrap, package install, or repo setup",
    ] {
        assert!(has(&prompt, needle), "{needle}");
    }
}

#[test]
fn plan_mode_keeps_write_enabled_prompts_actionable() {
    let prompt = build(
        "Create a weather app script with tests",
        Mode::AutoEdit,
        with_plan(WRITE),
    );
    assert!(has(&prompt, "Planning mode is enabled for this session"));
    assert!(has(
        &prompt,
        "continue the task normally under the current mode and runtime permissions"
    ));
    assert!(has(&prompt, "write access"));
    assert!(has(&prompt, "create or update files directly"));
}

#[test]
fn plan_mode_does_not_override_read_only_runtime_guidance() {
    let prompt = build(
        "Create a weather app script with tests",
        Mode::FullAuto,
        with_plan(READ_ONLY),
    );
    assert!(has(&prompt, "Planning mode is enabled for this session"));
    assert!(has(&prompt, "runtime permissions are read-only"));
    assert!(!has(&prompt, "write access"));
}

#[test]
fn builds_a_planning_prompt_that_stays_plan_only_and_includes_constraints() {
    let constraints = vec!["Keep the change scoped to the current workspace.".to_string()];
    let prompt = build_planning_prompt(&PlanningPromptParams {
        task: "Delete everything in hello.py and replace it with a starter hello_world.py script.",
        constraints: &constraints,
        ..PlanningPromptParams::default()
    });
    for needle in [
        "plan-only turn",
        "Do not implement the task",
        "Files, Steps, Assumptions, Risks",
        "Active constraints:",
        "Task:",
    ] {
        assert!(has(&prompt, needle), "{needle}");
    }
}

#[test]
fn planning_prompt_asks_for_a_final_message_that_contains_only_the_plan() {
    let prompt = build_planning_prompt(&PlanningPromptParams {
        task: "Add a --json flag.",
        ..PlanningPromptParams::default()
    });
    assert!(has(&prompt, "final message must contain only the plan"));
    assert!(has(&prompt, "before your last tool call"));
}

#[test]
fn builds_an_approved_plan_execution_prompt_that_tells_ubume_to_implement_now() {
    let prompt = build_plan_execution_prompt(
        "Delete everything in hello.py and replace it with a starter hello_world.py script.",
        "## Files\n- hello.py\n- hello_world.py",
        &["Keep it minimal.".to_string()],
    );
    for needle in [
        "approved the following plan",
        "implement it now",
        "Do the work in the workspace instead of re-planning",
        "Approved plan:",
        "Additional constraints:",
    ] {
        assert!(has(&prompt, needle), "{needle}");
    }
}

fn kind(prompt: &str, response: &str) -> HollowResponseResult {
    detect_hollow_response(prompt, response)
}

#[test]
fn detects_greetings_as_hollow_with_kind_greeting() {
    for greeting in ["Hello.", "Hi!", "Hey", "Sure.", "Okay", "Sounds good"] {
        let result = kind("create a file", greeting);
        assert!(result.is_hollow, "{greeting}");
        assert_eq!(result.kind, HollowResponseKind::Greeting);
    }
}

#[test]
fn detects_filler_acknowledgments_as_hollow_with_kind_filler() {
    for filler in ["Thanks.", "Thank you!", "No problem", "Will do", "Noted"] {
        let result = kind("create a file", filler);
        assert!(result.is_hollow, "{filler}");
        assert_eq!(result.kind, HollowResponseKind::Filler);
    }
}

#[test]
fn detects_clarification_questions_as_hollow_with_kind_clarification() {
    for question in [
        "Can you clarify?",
        "Could you specify the path?",
        "What do you mean?",
    ] {
        let result = kind("create a file", question);
        assert!(result.is_hollow, "{question}");
        assert_eq!(result.kind, HollowResponseKind::Clarification);
    }
}

#[test]
fn detects_empty_or_whitespace_as_hollow_with_kind_filler() {
    assert!(kind("create a file", "").is_hollow);
    assert!(kind("create a file", "   ").is_hollow);
    assert_eq!(kind("create a file", "").kind, HollowResponseKind::Filler);
}

#[test]
fn detects_short_no_action_responses_for_write_intent_prompts() {
    let result = kind("create a new script file", "Let me think about that.");
    assert!(result.is_hollow);
    assert_eq!(result.kind, HollowResponseKind::ShortNoAction);
}

#[test]
fn does_not_flag_valid_short_responses_with_action_confirmation() {
    let result = kind("create a file", "Done, created the file.");
    assert!(!result.is_hollow);
    assert_eq!(result.kind, HollowResponseKind::None);
}

#[test]
fn does_not_flag_longer_task_completions() {
    let long = "I've created the file at src/utils/helper.ts with the requested utility functions. The module exports three helpers for string manipulation.";
    assert!(!kind("create a utility file", long).is_hollow);
}

#[test]
fn does_not_flag_responses_containing_code_blocks() {
    assert!(!kind("create a script", "Here:\n```js\nconsole.log('hi');\n```").is_hollow);
}

#[test]
fn does_not_flag_greetings_when_prompt_has_no_write_intent() {
    for prompt in ["Hello", "Hi there", "Hey", "What's up"] {
        assert!(!kind(prompt, "Hello!").is_hollow, "{prompt}");
    }
}

#[test]
fn does_not_flag_filler_when_prompt_is_conversational() {
    assert!(!kind("thanks for that", "You're welcome!").is_hollow);
}

#[test]
fn case_folding_is_ascii_only_as_in_javascript_without_the_unicode_flag() {
    // The Kelvin sign and the long s fold to k and s under Unicode rules, but not in the
    // reference's patterns.
    assert!(!prompt_has_write_intent("ma\u{212A}e a \u{17F}cript"));
    assert!(prompt_has_write_intent("MAKE a SCRIPT"));
}

#[test]
fn write_intent_needs_an_action_word_with_a_noun_or_a_file_type() {
    assert!(prompt_has_write_intent("Create a new CLI script and tests"));
    assert!(prompt_has_write_intent("update the config json"));
    // A noun and a file type without an action no longer count as a write request.
    assert!(!prompt_has_write_intent("the project files in json"));
    assert!(!prompt_has_write_intent("fix"));
}
