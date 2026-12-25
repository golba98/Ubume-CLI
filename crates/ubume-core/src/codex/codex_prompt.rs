//! Prompt assembly and response heuristics for Codex planning and execution. Write intent and
//! the cleanup and hollow-response checks guide orchestration only: they run no tools and do
//! not prove that any requested file work happened.
//!
//! The patterns follow JavaScript's regular expressions without the `u` flag: `\b` and case
//! folding are ASCII-only, `\s` is JavaScript's whitespace set and `.` stops at the four line
//! terminators.

use std::sync::LazyLock;

use regex::Regex;
use ubume_text::js;
use ubume_text::normalize_line_breaks;

use crate::config::runtime_types::ResolvedRuntimeConfig;
use crate::config::settings::Mode;
use crate::session::plan_flow::{PlanFeedbackMode, PlanFeedbackRequest};
use crate::session::types::{RunToolActivity, ToolStatus};
use crate::workspace::project_instructions::ProjectInstructions;

/// The characters JavaScript's `\s` matches, as the inside of a character class.
const JS_SPACE: &str =
    r"\t\n\x0B\x0C\r \xA0\x{1680}\x{2000}-\x{200A}\x{2028}\x{2029}\x{202F}\x{205F}\x{3000}\x{FEFF}";

/// JavaScript's `.` without the `s` flag.
const JS_DOT: &str = r"[^\n\r\x{2028}\x{2029}]";

/// Compiles a pattern written with `@S` for the inside of JavaScript's `\s` class and `@D` for
/// its `.`.
fn pattern(source: &str) -> Regex {
    let source = source.replace("@S", JS_SPACE).replace("@D", JS_DOT);
    Regex::new(&source).expect("a valid pattern")
}

fn patterns(sources: &[&str]) -> Vec<Regex> {
    sources.iter().map(|source| pattern(source)).collect()
}

// ─── Write-intent detection ──────────────────────────────────────────────────────────────

static WRITE_INTENT_PATTERNS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    patterns(&[
        r"(?-u:\b)(?i-u:create|make|build|implement|add|generate|write|scaffold|fix|edit|update|refactor|cleanup|clean up|delete|remove|prune|purge)(?-u:\b)",
        r"(?-u:\b)(?i-u:file|files|folder|folders|directory|directories|artifact|artifacts|generated|cache|caches|build|dist|coverage|app|component|script|cli|project|test|tests|bug|feature)(?-u:\b)",
        r"(?-u:\b)(?i-u:py|python|ts|tsx|js|jsx|json|md|html|css|sql|yaml|yml|toml)(?-u:\b)",
    ])
});

static GENERATED_CLEANUP_ACTION: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"(?-u:\b)(?i-u:cleanup|clean up|delete|remove|prune|purge)(?-u:\b)"));

static GENERATED_CLEANUP_SAFE_TARGET: LazyLock<Regex> = LazyLock::new(|| {
    pattern(
        r"(?-u:\b)(?i-u:clearly safe|safe generated|generated|cache|caches|cached|build artifacts?|temporary|temp|tmp|dist|coverage|out|\.cache|node_modules)(?-u:\b)",
    )
});

static BROAD_DESTRUCTIVE_CLEANUP: LazyLock<Regex> = LazyLock::new(|| {
    pattern(
        r"(?-u:\b)(?i-u:delete|remove|cleanup|clean up|wipe|purge|prune)[@S]+(?i-u:everything|entire|whole|repo|repository|workspace|project)(?-u:\b)",
    )
});

// The reference also has a negative lookahead for "generated", "clearly safe" and "safe
// generated" before the noun; none of the nouns can start with those words, so it never
// rejects a match and is left out.
static BROAD_ALL_FILES_CLEANUP: LazyLock<Regex> = LazyLock::new(|| {
    pattern(
        r"(?-u:\b)(?i-u:delete|remove|cleanup|clean up|wipe|purge|prune)[@S]+(?i-u:all)[@S]+(?i-u:files|folders|directories|contents)(?-u:\b)",
    )
});

static FORCEFUL_DELETE: LazyLock<Regex> = LazyLock::new(|| {
    pattern(
        r"(?-u:\b)(?:(?i-u:rm)[@S]+-(?i-u:rf)|(?i-u:rmdir)[@S]+/(?i-u:s)|(?i-u:del)[@S]+/(?i-u:[fsq])|(?i-u:format|nuke|wipe))(?-u:\b)",
    )
});

/// Whether to switch from suggest to auto-edit, and the mode the run ends up in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExecutionModeDecision {
    pub mode: Mode,
    /// Always false: suggest mode is never raised because of the prompt.
    pub auto_upgraded: bool,
}

const TERMINAL_RESPONSE_INSTRUCTIONS: [&str; 7] = [
    "Final answer style for this terminal UI:",
    "- Keep answers compact unless the user asks for detail.",
    "- Prefer terminal-native section labels like Purpose:, Main parts:, Result:, and Next:.",
    "- Reference local files with short relative paths such as src/App.tsx, not Markdown links.",
    "- Do not include absolute local paths like C:/Users/... or file://... unless the user explicitly asks for them.",
    "- Preserve useful file references, but avoid web-style local Markdown links in final answers.",
    "- Answer simple questions simply and do not over-explain.",
];

/// Whether a prompt reads as a request to change files: an action word appears together
/// with a file-ish noun or a file type. Guidance only, never
/// permission.
pub fn prompt_has_write_intent(prompt: &str) -> bool {
    let normalized = js::trim(prompt);
    if normalized.is_empty() {
        return false;
    }
    WRITE_INTENT_PATTERNS[0].is_match(normalized)
        && (WRITE_INTENT_PATTERNS[1].is_match(normalized)
            || WRITE_INTENT_PATTERNS[2].is_match(normalized))
}

/// Whether a prompt asks narrowly for generated artifacts (caches, build output, temporary
/// folders) to be cleaned up, and not for anything broad or forceful.
pub fn is_clearly_safe_generated_cleanup_request(prompt: &str) -> bool {
    let normalized = js::trim(prompt);
    if normalized.is_empty() {
        return false;
    }
    if BROAD_DESTRUCTIVE_CLEANUP.is_match(normalized)
        || BROAD_ALL_FILES_CLEANUP.is_match(normalized)
        || FORCEFUL_DELETE.is_match(normalized)
    {
        return false;
    }
    GENERATED_CLEANUP_ACTION.is_match(normalized)
        && GENERATED_CLEANUP_SAFE_TARGET.is_match(normalized)
}

/// The requested mode, kept as it is: a prompt that sounds like a write never raises suggest
/// mode to auto-edit.
pub fn resolve_execution_mode(requested_mode: Mode, _prompt: &str) -> ExecutionModeDecision {
    ExecutionModeDecision {
        mode: requested_mode,
        auto_upgraded: false,
    }
}

static FILE_CREATION: LazyLock<Regex> = LazyLock::new(|| {
    pattern(
        r"^(?i-u:make|create|generate|add|write)[@S]+(?:(?i-u:a)[@S]+|(?i-u:an)[@S]+|(?i-u:new)[@S]+)?(?:(?i-u:text)[@S]+|(?i-u:markdown)[@S]+|(?i-u:js)[@S]+|(?i-u:ts)[@S]+|(?i-u:python)[@S]+)?(?i-u:file|script|document)[@S]*(?i-u:about|saying|for|called|named|with)?[@S]*(@D*)$",
    )
});
static EXPLICIT_EXACT_NAME: LazyLock<Regex> = LazyLock::new(|| {
    pattern(r#"^(?i-u:called|named|save as)[@S]+['"]?([a-zA-Z0-9_\-.]+\.[a-zA-Z0-9]+)['"]?$"#)
});
static HAS_EXTENSION: LazyLock<Regex> = LazyLock::new(|| pattern(r"\.[a-zA-Z0-9]{1,5}(?:[@S]|$)"));
static HAS_QUOTES: LazyLock<Regex> = LazyLock::new(|| pattern(r#"['"]([^'"]+)['"]"#));

fn enrich_file_creation_prompt(prompt: &str) -> String {
    let normalized = js::trim(prompt);
    if normalized.is_empty() {
        return prompt.to_string();
    }
    let Some(captures) = FILE_CREATION.captures(normalized) else {
        return prompt.to_string();
    };
    let description = js::trim(captures.get(1).map_or("", |group| group.as_str()));
    if description.is_empty() {
        return [
            prompt,
            "",
            "System Instructions for File Creation:",
            "- The user requested a new file but didn't specify a name.",
            "- Infer a sensible default filename (like 'untitled.txt' or 'scratch.md') and add content if context implies it. Do not create an empty file without an extension.",
        ]
        .join("\n");
    }

    if EXPLICIT_EXACT_NAME.is_match(description)
        || HAS_EXTENSION.is_match(description)
        || HAS_QUOTES.is_match(description)
    {
        return [
            prompt,
            "",
            "System Instructions for File Creation:",
            "- The user provided an explicit filename (detected via quotes, extension, or direct naming).",
            "- Create the file exactly as designated.",
        ]
        .join("\n");
    }

    [
        prompt,
        "",
        "System Instructions for File Creation:",
        "- The request is a natural-language description, NOT a literal filename.",
        "- DO NOT use the entire sentence as the filename (e.g., do not create 'how much i love rean go').",
        "- Infer intent and generate a short, sensible filename (e.g., 'rean-love-note.txt', 'project-ideas.md').",
        "- Include an appropriate file extension.",
        "- The request implies content, so generate appropriate starter content. DO NOT create an empty file.",
    ]
    .join("\n")
}

/// What a plan-only turn is built from.
#[derive(Debug, Clone, Copy, Default)]
pub struct PlanningPromptParams<'a> {
    pub task: &'a str,
    pub constraints: &'a [String],
    /// The draft being revised, if any.
    pub current_plan: Option<&'a str>,
    pub pending_feedback: Option<&'a PlanFeedbackRequest>,
}

/// The prompt for a plan-only turn: the task, the constraints, the draft being revised and
/// the user's feedback. Asks for a plan and nothing else.
pub fn build_planning_prompt(params: &PlanningPromptParams<'_>) -> String {
    let mut sections: Vec<String> = [
        "Plan-only turn.",
        "Do not implement the task, do not claim to have edited files, and do not describe completed changes.",
        "Produce a concise, repo-aware implementation plan in Markdown.",
        "Include these sections in order: Files, Steps, Assumptions, Risks.",
        "Under Files, list the files you expect to create, modify, or delete when they can be inferred.",
        "Under Steps, give concrete implementation steps.",
        "Under Assumptions, capture reasonable inferences you are making.",
        "Under Risks, note obvious risks, confirmations, or scope boundaries.",
        "Keep the plan focused and actionable. Do not ask for approval inside the plan.",
        "Your final message must contain only the plan. Do any exploration and commentary before your last tool call; do not add a preamble, summary, or closing remarks around the plan.",
        "",
        "Task:",
    ]
    .iter()
    .map(|line| line.to_string())
    .collect();
    sections.push(js::trim(params.task).to_string());

    if !params.constraints.is_empty() {
        sections.extend(["".to_string(), "Active constraints:".to_string()]);
        for constraint in params.constraints {
            sections.push(format!("- {constraint}"));
        }
    }

    if let Some(plan) = params.current_plan.map(js::trim)
        && !plan.is_empty()
    {
        sections.extend([
            "".to_string(),
            "Current approved draft plan:".to_string(),
            plan.to_string(),
        ]);
    }

    if let Some(feedback) = params.pending_feedback {
        let text = js::trim(&feedback.text);
        if !text.is_empty() {
            let label = match feedback.mode {
                PlanFeedbackMode::Revise => "Revision request",
                PlanFeedbackMode::Constraints => "Additional constraints",
            };
            sections.extend(["".to_string(), format!("{label}:"), text.to_string()]);
        }
    }

    sections.join("\n")
}

/// The prompt that carries out an approved plan. Runtime permissions are unchanged.
pub fn build_plan_execution_prompt(
    task: &str,
    approved_plan: &str,
    constraints: &[String],
) -> String {
    let mut sections: Vec<String> = vec![
        "The user approved the following plan. Implement it now.".into(),
        "Do the work in the workspace instead of re-planning.".into(),
        "Only pause if you discover a genuinely blocking issue.".into(),
        "".into(),
        "Original task:".into(),
        js::trim(task).into(),
        "".into(),
        "Approved plan:".into(),
        js::trim(approved_plan).into(),
    ];
    if !constraints.is_empty() {
        sections.extend(["".to_string(), "Additional constraints:".to_string()]);
        for constraint in constraints {
            sections.push(format!("- {constraint}"));
        }
    }
    sections.join("\n")
}

// ─── Hollow response detection ───────────────────────────────────────────────────────────

crate::string_enum! {
    /// Why a response to a request for changes looks empty.
    pub enum HollowResponseKind {
        Greeting = "greeting",
        Filler = "filler",
        Clarification = "clarification",
        ShortNoAction = "short-no-action",
        None = "none",
    }
}

/// Whether a response looks hollow, of what kind, and a short reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HollowResponseResult {
    pub is_hollow: bool,
    pub kind: HollowResponseKind,
    pub reason: String,
}

impl HollowResponseResult {
    fn hollow(kind: HollowResponseKind, reason: &str) -> HollowResponseResult {
        HollowResponseResult {
            is_hollow: true,
            kind,
            reason: reason.to_string(),
        }
    }

    fn none() -> HollowResponseResult {
        HollowResponseResult {
            is_hollow: false,
            kind: HollowResponseKind::None,
            reason: String::new(),
        }
    }
}

static GREETING_PATTERNS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    patterns(&[
        r"^(?i-u:hello|hi|hey|sure|okay|ok|got it|understood|of course|absolutely|certainly|great|sounds good)[.!]?[@S]*$",
        r"^(?i-u:i(?:'m| am) (?:ready|here|available|happy to help))[.!]?[@S]*$",
        r"^(?i-u:how can i (?:help|assist) (?:you )?(?:today|now)?)[?!]?[@S]*$",
    ])
});

static FILLER_PATTERNS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    patterns(&[
        r"^(?i-u:thanks|thank you|no problem|you're welcome|will do|on it|noted)[.!]?[@S]*$",
    ])
});

static CLARIFICATION_PATTERNS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    patterns(&[
        r"^(?i-u:can you|could you|what|which|where|please)(?-u:\b)@D+(?-u:\b)(?i-u:clarify|specify|provide|tell me|explain|mean)(?-u:\b)@D*[?.]?[@S]*$",
    ])
});

static ACTION_CONFIRMATION_PATTERNS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    patterns(&[
        r"(?-u:\b)(?i-u:created?|wrote|written|updated?|modified?|added?|deleted?|removed?|changed?|fixed?|built?|generated?|scaffolded?|refactored?)(?-u:\b)",
        r"(?-u:\b)(?i-u:file|files|function|class|component|module|directory|folder)(?-u:\b)",
        r"```",
        r"\[QUESTION\]:",
    ])
});

/// Classifies an empty, greeting, filler, clarifying or too-short response, but only when
/// the prompt asked for changes. It does not check the files.
pub fn detect_hollow_response(prompt: &str, response: &str) -> HollowResponseResult {
    let trimmed = js::trim(response);
    // Only a prompt that asked for work can get a hollow answer: "Hello" back for "Hello"
    // is normal.
    if !prompt_has_write_intent(prompt) {
        return HollowResponseResult::none();
    }
    if trimmed.is_empty() {
        return HollowResponseResult::hollow(HollowResponseKind::Filler, "Empty response");
    }
    if GREETING_PATTERNS.iter().any(|p| p.is_match(trimmed)) {
        return HollowResponseResult::hollow(HollowResponseKind::Greeting, "Generic greeting");
    }
    if FILLER_PATTERNS.iter().any(|p| p.is_match(trimmed)) {
        return HollowResponseResult::hollow(HollowResponseKind::Filler, "Filler acknowledgment");
    }
    if CLARIFICATION_PATTERNS.iter().any(|p| p.is_match(trimmed)) {
        return HollowResponseResult::hollow(
            HollowResponseKind::Clarification,
            "Clarification question",
        );
    }
    if js::utf16_len(trimmed) < 80
        && !ACTION_CONFIRMATION_PATTERNS
            .iter()
            .any(|p| p.is_match(trimmed))
    {
        return HollowResponseResult::hollow(
            HollowResponseKind::ShortNoAction,
            "Short response with no action confirmation",
        );
    }
    HollowResponseResult::none()
}

// ─── Prompt builders ─────────────────────────────────────────────────────────────────────

/// The policy part of a runtime, as callers that hold only a mode pass it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PromptRuntimePolicy<'a> {
    pub approval_policy: &'a str,
    pub sandbox_mode: &'a str,
    pub plan_mode: Option<bool>,
}

/// What [`build_codex_prompt`] reads from the runtime: a mode with an optional policy, or a
/// whole resolved runtime.
#[derive(Debug, Clone, Copy)]
pub enum PromptRuntime<'a> {
    Mode {
        mode: Mode,
        policy: Option<PromptRuntimePolicy<'a>>,
    },
    Resolved(&'a ResolvedRuntimeConfig),
}

fn resolve_prompt_runtime<'a>(runtime: &PromptRuntime<'a>) -> (Mode, &'a str, bool) {
    match runtime {
        PromptRuntime::Mode { mode, policy } => (
            *mode,
            policy.map_or("workspace-write", |policy| policy.sandbox_mode),
            policy.and_then(|policy| policy.plan_mode).unwrap_or(false),
        ),
        PromptRuntime::Resolved(config) => (
            config.mode,
            config.policy.sandbox_mode.id(),
            config.plan_mode,
        ),
    }
}

fn project_instructions_section(project_instructions: Option<&ProjectInstructions>) -> Vec<String> {
    let Some(instructions) = project_instructions else {
        return Vec::new();
    };
    let content = js::trim(&instructions.content);
    if content.is_empty() {
        return Vec::new();
    }
    vec![
        "Project instructions:".to_string(),
        format!("Loaded from: {}", instructions.path),
        content.to_string(),
        String::new(),
    ]
}

const CONTINUATION_LINES: [&str; 5] = [
    "Default to best-effort continuation instead of stopping for clarification.",
    "If a detail is missing but non-critical, make the most reasonable assumption and state it briefly.",
    "If multiple paths are possible, choose one sensible path and continue.",
    "Only ask a blocking follow-up question if proceeding would likely use the wrong file, wrong command, destructive behavior, or produce fundamentally incorrect output.",
    "If you are truly blocked on one critical missing fact, end the response with exactly one line in this format: [QUESTION]: <your question>",
];

/// Wraps a prompt with guidance that matches the runtime's permissions and the loaded
/// project instructions. A raw prompt policy skips this at the provider boundary.
pub fn build_codex_prompt(
    prompt: &str,
    runtime: PromptRuntime<'_>,
    project_instructions: Option<&ProjectInstructions>,
) -> String {
    let enriched = enrich_file_creation_prompt(prompt);
    let (mode, sandbox_mode, plan_mode) = resolve_prompt_runtime(&runtime);
    let instructions = project_instructions_section(project_instructions);
    let plan_mode_lines: &[&str] = if plan_mode {
        &[
            "Planning mode is enabled for this session.",
            "Start by giving a concise, repo-aware plan for how you will handle the task.",
            "After the plan, continue the task normally under the current mode and runtime permissions.",
            "Do not treat planning mode as a permission change and do not silently switch execution modes.",
        ]
    } else {
        &[]
    };

    let mut lines: Vec<&str> = vec![
        "The user request below is the task to handle now.",
        "Do not reply with generic readiness or ask what they want changed if the request is already specific.",
    ];
    lines.extend_from_slice(plan_mode_lines);

    if sandbox_mode == "read-only" || mode == Mode::Suggest {
        if sandbox_mode == "read-only" {
            lines.extend([
                "Runtime permissions are read-only for this turn.",
                "Inspect files and answer carefully, but do not claim to have edited files unless you actually could.",
            ]);
        } else {
            lines.extend([
                "The current permissions allow workspace edits, but this turn is still in suggest mode.",
                "Inspect the repo and answer carefully without making file changes in this turn.",
            ]);
        }
        lines.extend(CONTINUATION_LINES);
    } else {
        if is_clearly_safe_generated_cleanup_request(prompt) {
            lines.extend([
                "Fast generated-file cleanup guidance:",
                "- Start with a shallow workspace inspection and act decisively.",
                "- Delete only conventional generated artifacts, caches, temporary folders, dependency installs, and build outputs inside the workspace.",
                "- Skip ambiguous, user-authored, source, config, docs, lock, and project files.",
                "- Attempt each safe cleanup target once.",
                "- If deletion is blocked by access denied, permission denied, a locked/in-use file, EACCES, EPERM, EBUSY, or Git lock metadata, stop immediately and report the blocked path and cause.",
                "- Do not retry, force-delete, change permissions, run setup/bootstrap commands, or continue broad analysis after a clear blocked-delete failure.",
                "- Do not do branch, bootstrap, package install, or repo setup work for this cleanup.",
                "- Summarize exactly what was removed and what was skipped.",
            ]);
        }
        lines.extend([
            "If the request is actionable, make the change in the workspace before responding.",
            "You are running inside the user's current workspace with write access.",
            if mode == Mode::FullAuto {
                "Act with strong autonomy: inspect the repo, create or update files directly, and run checks when helpful."
            } else {
                "Act like a coding agent: inspect the repo, create or update files directly, and prefer real workspace edits over large pasted code blocks."
            },
        ]);
        lines.extend(CONTINUATION_LINES);
        lines.push("After doing the work, summarize what changed.");
    }

    lines.extend(TERMINAL_RESPONSE_INSTRUCTIONS);
    lines.push("");
    lines.extend(instructions.iter().map(String::as_str));
    lines.push("Task:");
    lines.push(&enriched);
    lines.join("\n")
}

/// Recovery guidance for a hollow response. The backend's own text is added only when
/// `verbose` is set and there is some.
pub fn format_hollow_response(
    result: &HollowResponseResult,
    raw_response: Option<&str>,
    verbose: bool,
) -> String {
    let lines: [&str; 2] = match result.kind {
        HollowResponseKind::Greeting => [
            "Task not executed — backend returned a generic greeting.",
            "Retry with a more specific instruction.",
        ],
        HollowResponseKind::Filler => [
            "Task not executed — backend acknowledged without acting.",
            "Retry with a more specific instruction.",
        ],
        HollowResponseKind::Clarification => [
            "Task not executed — backend asked for clarification instead of acting.",
            "Rephrase with more detail, or switch to suggest mode.",
        ],
        HollowResponseKind::ShortNoAction => [
            "No action confirmed — response too brief for a write-intent prompt.",
            "Verify workspace files manually, or retry.",
        ],
        HollowResponseKind::None => [
            "Task not executed — unexpected backend response.",
            "Retry with a more specific instruction.",
        ],
    };
    let mut output = lines.join("\n");
    if let Some(raw) = raw_response
        && verbose
        && !raw.is_empty()
    {
        output.push_str("\n\nBackend response: ");
        output.push_str(raw);
    }
    output
}

// ─── Blocked cleanup detection ───────────────────────────────────────────────────────────

static DELETE_COMMAND: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"(?:^|[@S;&|])(?i-u:remove-item|rm|rmdir|del|erase|unlink)(?-u:\b)"));

static BLOCKED_DELETE_CAUSES: LazyLock<Vec<(Regex, &'static str)>> = LazyLock::new(|| {
    [
        (
            r#"(?:^|[\\/])(?i-u:\.git)[\\/][^@S"'`]*(?i-u:\.lock)(?-u:\b)|(?:^|[\\/])?(?i-u:config\.lock)(?-u:\b)|(?i-u:\.lock)(?-u:\b)"#,
            "lock artifact",
        ),
        (r"(?-u:\b)(?i-u:EACCES)(?-u:\b)", "access denied"),
        (r"(?-u:\b)(?i-u:EPERM)(?-u:\b)", "permission denied"),
        (r"(?-u:\b)(?i-u:EBUSY)(?-u:\b)", "file is busy or locked"),
        (
            r"(?i-u:access)(?:[@S]+(?i-u:to)[@S]+(?i-u:the)[@S]+(?i-u:path))?[@S]+@D*?[@S]+(?i-u:denied)|(?i-u:access is denied)",
            "access denied",
        ),
        (
            r"(?i-u:permission denied|operation not permitted)",
            "permission denied",
        ),
        (
            r"(?i-u:being used by another process|file is in use|resource busy|text file busy|device or resource busy)",
            "file is locked or in use",
        ),
    ]
    .into_iter()
    .map(|(source, label)| (pattern(source), label))
    .collect()
});

static PATH_PATTERNS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    patterns(&[
        r#"(?i-u:Access to the path) ['"]([^'"]+)['"] (?i-u:is denied)"#,
        r#"(?i-u:EPERM|EACCES|EBUSY)[^,\n\r]*,[@S]*(?i-u:unlink|rmdir|rm|open|scandir)[@S]+['"]?([^'"\n\r]+)['"]?"#,
        r#"(?i-u:cannot|can't|failed to|unable to)[@S]+(?i-u:remove|delete|unlink|rmdir)[^'"\n\r]*['"]([^'"]+)['"]"#,
        r#"(?i-u:being used by another process|file is in use|permission denied|access is denied)[^'"\n\r]*['"]([^'"]+)['"]"#,
        r#"((?:(?i-u:\.git)[\\/])?[^@S"'`]+(?i-u:\.lock))(?-u:\b)"#,
    ])
});

fn normalize_text(value: Option<&str>) -> String {
    js::trim(&normalize_line_breaks(value.unwrap_or(""))).to_string()
}

fn find_cause(text: &str) -> Option<&'static str> {
    BLOCKED_DELETE_CAUSES
        .iter()
        .find(|(pattern, _)| pattern.is_match(text))
        .map(|(_, label)| *label)
}

fn find_blocked_path(text: &str) -> Option<String> {
    PATH_PATTERNS.iter().find_map(|pattern| {
        let captures = pattern.captures(text)?;
        let path = js::trim(captures.get(1)?.as_str());
        if path.is_empty() {
            return None;
        }
        Some(path.trim_end_matches(['.', ',', ';', ':']).to_string())
    })
}

/// Recognizes a failed delete command whose output shows a lock or a permission problem, and
/// returns the message that stops the cleanup; `None` otherwise.
pub fn get_blocked_cleanup_failure(activity: &RunToolActivity) -> Option<String> {
    if activity.status != ToolStatus::Failed {
        return None;
    }
    let command = normalize_text(Some(&activity.command));
    let summary = normalize_text(activity.summary.value().map(String::as_str));
    let combined = [command.as_str(), summary.as_str()]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    if command.is_empty() || !DELETE_COMMAND.is_match(&command) {
        return None;
    }

    let cause = find_cause(&combined)?;
    let target = find_blocked_path(&combined)
        .map(|path| format!("\nBlocked item: {path}"))
        .unwrap_or_default();
    let cause_line = format!("Cause: {cause}.");
    Some(
        [
            "Cleanup stopped because a safe generated artifact could not be deleted.",
            cause_line.as_str(),
            target.as_str(),
            "Ubume stopped after the first clear blocked-delete signal to avoid retrying a doomed cleanup.",
        ]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("\n"),
    )
}
