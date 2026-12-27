//! Reads the plain-text transcript older Codex versions print instead of JSON events: noise
//! and metadata are filtered out, assistant text is told apart from thinking and tool output,
//! and the order of replies and tool activity is kept.
//!
//! The patterns follow JavaScript's regular expressions without the `u` flag: `\b` and case
//! folding are ASCII-only and `\s` is JavaScript's whitespace set.
//!
//! The stream parser has two timers in the reference: a partial line is shown after 100 ms,
//! and an unclosed code fence is shown after 3 s. Here they are deadlines: the caller polls
//! with [`CodexTranscriptStreamParser::poll`] (or reads
//! [`CodexTranscriptStreamParser::next_deadline`]), and feeding or flushing first runs any
//! timer already due, as the event loop would have.

use std::sync::LazyLock;

use regex::Regex;
use ubume_json::Tri;
use ubume_text::sanitize::sanitize_terminal_output;
use ubume_text::{js, normalize_line_breaks};

use crate::clock::{Clock, Millis};
use crate::session::tool_details::{ToolDetails, ToolKind};
use crate::session::types::{RunToolActivity, ToolStatus};

/// The characters JavaScript's `\s` matches, as the inside of a character class.
const JS_SPACE: &str =
    r"\t\n\x0B\x0C\r \xA0\x{1680}\x{2000}-\x{200A}\x{2028}\x{2029}\x{202F}\x{205F}\x{3000}\x{FEFF}";

/// Compiles a pattern written with `@S` for the inside of JavaScript's `\s` class.
fn pattern(source: &str) -> Regex {
    Regex::new(&source.replace("@S", JS_SPACE)).expect("a valid pattern")
}

fn patterns(sources: &[&str]) -> Vec<Regex> {
    sources.iter().map(|source| pattern(source)).collect()
}

static ANSI_ESCAPE: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"\x1B(?:[@-Z\\-_]|\[[0-?]*[ -/]*[@-~])"));
static NON_PRINTABLE_CONTROLS: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"[\x00-\x08\x0B\x0C\x0E-\x1F\x7F]"));
static BOX_DRAWING_BLOCK_ELEMENTS: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"[\x{2500}-\x{259F}]"));

const NOISE_EXACT_LINES: &[&str] = &[
    "reading additional input from stdin...",
    "tokens used",
    "user",
    "codex",
    "assistant",
    // Lines of the wrapped prompt that the tool echoes back.
    "the user request below is the task to handle now.",
    "do not reply with generic readiness or ask what they want changed if the request is already specific.",
    "runtime permissions are read-only for this turn.",
    "inspect files and answer carefully, but do not claim to have edited files unless you actually could.",
    "the current permissions allow workspace edits, but this turn is still in suggest mode.",
    "inspect the repo and answer carefully without making file changes in this turn.",
    "if the request is actionable, make the change in the workspace before responding.",
    "you are running inside the user's current workspace with write access.",
    "only ask a follow-up question if a required detail is truly missing and blocks the work.",
    "default to best-effort continuation instead of stopping for clarification.",
    "if a detail is missing but non-critical, make the most reasonable assumption and state it briefly.",
    "if multiple paths are possible, choose one sensible path and continue.",
    "only ask a blocking follow-up question if proceeding would likely use the wrong file, wrong command, destructive behavior, or produce fundamentally incorrect output.",
    "if you are truly blocked on one critical missing fact, end the response with exactly one line in this format: [question]: <your question>",
    "after doing the work, summarize what changed.",
    "you are in read-only mode, so inspect files and answer carefully, but do not claim to have edited files unless you actually could.",
    "task:",
    // Section headers that can leak from prompt scaffolding.
    "analysis",
    "analysis:",
    "suggestions",
    "suggestions:",
    "summary",
    "summary:",
    "no code changes are needed",
    "no code changes are needed.",
];

const NOISE_PREFIXES: &[&str] = &[
    "OpenAI Codex v",
    "workdir:",
    "model:",
    "provider:",
    "approval:",
    "sandbox:",
    "reasoning effort:",
    "reasoning summaries:",
    "session id:",
    "auth:",
    // Catches "tokens used", "tokens used:", "tokens used1,969" and the like.
    "tokens used",
    "act with strong autonomy",
    "act like a coding agent",
    "use these markers to structure",
    "hidden workflow",
    "internal rubric",
    "prompt-management",
    "tool-selection rationale",
];

fn has_noise_prefix(lower: &str) -> bool {
    NOISE_PREFIXES
        .iter()
        .any(|prefix| lower.starts_with(&prefix.to_lowercase()))
}

/// Removes ANSI color and control sequences before the transcript is classified.
pub fn strip_ansi(text: &str) -> String {
    ANSI_ESCAPE.replace_all(text, "").into_owned()
}

static STDERR_NOISE_PATTERNS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    patterns(&[
        // Progress fractions: [3/10]
        r"\[[0-9]+/[0-9]+\]",
        // Bare fractions: 3/10
        r"^[@S]*[0-9]+/[0-9]+[@S]*$",
        // Percentages: 45.2%
        r"[0-9]+(?:\.[0-9]+)?%",
        // Progress bars: ####, ====, ....
        r"^[@S#=.]+$",
        // Spinner characters
        r"^[@S⠋⠙⠹⠸⠼⠴⠦⠧⠇⠏\-\\|/]+$",
        // Node.js warnings: (node:1234)
        r"^\(node:[0-9]+\)",
        r"(?i-u:DeprecationWarning:)",
        r"(?i-u:ExperimentalWarning:)",
        r"^[@S]*(?i-u:Warning:)",
    ])
});

/// Whether a line of Codex's error output is metadata, progress or a runtime warning rather
/// than something to show.
pub fn is_stderr_noise(line: &str) -> bool {
    if is_noise_line(line) {
        return true;
    }
    let trimmed = js::trim(line);
    if trimmed.is_empty() {
        return true;
    }
    STDERR_NOISE_PATTERNS
        .iter()
        .any(|pattern| pattern.is_match(trimmed))
}

/// Removes control characters that could move the cursor or corrupt the layout, keeping
/// tabs and line breaks.
pub fn strip_non_printable_controls(text: &str) -> String {
    NON_PRINTABLE_CONTROLS.replace_all(text, "").into_owned()
}

static FE_COMPLETE: LazyLock<Regex> = LazyLock::new(|| pattern(r"^\x1B[@-Z\\-_]"));
static CSI_COMPLETE: LazyLock<Regex> = LazyLock::new(|| pattern(r"^\x1B\[[0-?]*[ -/]*[@-~]"));
static OSC_COMPLETE: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"^\x1B\][^\x07\x1B]*(?:\x07|\x1B\\)"));

/// Cleans chunks of the tool's output before the stream parser sees them, holding back an
/// escape sequence that a chunk boundary cut in two.
#[derive(Debug, Default, Clone)]
pub struct StdoutSanitizer {
    carryover: String,
}

fn sanitize_chunk(text: &str) -> String {
    let cleaned = sanitize_terminal_output(text);
    BOX_DRAWING_BLOCK_ELEMENTS
        .replace_all(&cleaned, "")
        .into_owned()
}

impl StdoutSanitizer {
    /// A sanitizer with nothing held back.
    pub fn new() -> StdoutSanitizer {
        StdoutSanitizer::default()
    }

    /// Cleans one chunk. An escape in the last 20 UTF-16 units that has not ended yet is
    /// kept for the next chunk.
    pub fn process(&mut self, chunk: &str) -> String {
        let input = std::mem::take(&mut self.carryover) + chunk;
        let length = js::utf16_len(&input);
        let tail_start = length.saturating_sub(20);
        if let Some(position) = input.bytes().rposition(|byte| byte == 0x1B)
            && js::utf16_len(&input[..position]) >= tail_start
        {
            let after_escape = &input[position..];
            let complete = FE_COMPLETE.is_match(after_escape)
                || CSI_COMPLETE.is_match(after_escape)
                || OSC_COMPLETE.is_match(after_escape);
            if !complete && js::utf16_len(after_escape) < 20 {
                self.carryover = after_escape.to_string();
                return sanitize_chunk(&input[..position]);
            }
        }
        sanitize_chunk(&input)
    }

    /// Cleans and returns whatever was held back.
    pub fn flush(&mut self) -> String {
        if self.carryover.is_empty() {
            return String::new();
        }
        let remaining = std::mem::take(&mut self.carryover);
        sanitize_chunk(&remaining)
    }
}

/// One report from the transcript stream parser.
#[derive(Debug, Clone, PartialEq)]
pub enum TranscriptEvent {
    /// A line of thinking or status, already trimmed at the end.
    ThinkingLine(String),
    /// New assistant text; every line after the first starts with a line break.
    AssistantDelta(String),
    ToolActivity(RunToolActivity),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Section {
    Preamble,
    Task,
    User,
    Assistant,
    ToolOutput,
    Postlude,
}

fn normalize_lines(raw: &str) -> Vec<String> {
    let cleaned = strip_non_printable_controls(&strip_ansi(raw));
    normalize_line_breaks(&cleaned)
        .split('\n')
        .map(|line| js::trim_end(line).to_string())
        .collect()
}

static DIVIDER: LazyLock<Regex> = LazyLock::new(|| pattern(r"^-+$"));

fn is_divider(line: &str) -> bool {
    let trimmed = js::trim(line);
    !trimmed.is_empty() && DIVIDER.is_match(trimmed)
}

/// Whether a line is the tool's metadata or chatter (banner, settings, echoed prompt
/// lines, dividers) and must not become assistant text.
pub fn is_noise_line(line: &str) -> bool {
    let trimmed = js::trim(line);
    if trimmed.is_empty() {
        return false;
    }
    if is_divider(trimmed) {
        return true;
    }
    let lower = trimmed.to_lowercase();
    if NOISE_EXACT_LINES.contains(&lower.as_str()) {
        return true;
    }
    has_noise_prefix(&lower)
}

fn is_assistant_label(line: &str) -> bool {
    let lower = js::trim(line).to_lowercase();
    lower == "assistant" || lower == "codex"
}

/// Lines that start tool or shell output: `$ cmd`, `> cmd`, `tool_call: shell`, fences
/// tagged for shell output, and the like. Such output is routed away from the reply.
static TOOL_EXEC_PATTERNS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    patterns(&[
        r"^[@S]*\$[@S]+[^@S]",
        r"^[@S]*>[@S]+[^@S]",
        r"^[@S]*(?i-u:tool_call)[@S]*:",
        r"^[@S]*```[@S]*(?i-u:ex|shell|bash|powershell|output|cmd)[@S]*$",
        r"^[@S]*\[(?i-u:running):?[@S]",
        r"^[@S]*\[(?i-u:exec(?:uting)?):?[@S]",
        r"^[@S]*(?i-u:executing)[@S]*:",
        r"^[@S]*(?i-u:reading)[@S]+(?i-u:file|from)[@S]+",
        r"^[@S]*(?i-u:scanning)[@S]+",
        r"^[@S]*(?i-u:searching)[@S]+",
        r"^[@S]*(?i-u:writing)[@S]+(?:(?i-u:to)[@S]+)?(?i-u:file)[@S]+",
        r"^[@S]*(?i-u:creating)[@S]+(?i-u:file)[@S]+",
        r"^[@S]*(?i-u:deleting)[@S]+(?i-u:file)[@S]+",
        r"^[@S]*\[(?i-u:tool):[@S]",
        r"^[@S]*\[(?i-u:function):[@S]",
        r"^[@S]*(?i-u:tool_use)[@S]*:",
        r"^[@S]*(?i-u:function_call)[@S]*:",
    ])
});

fn is_tool_exec_start(line: &str) -> bool {
    TOOL_EXEC_PATTERNS
        .iter()
        .any(|pattern| pattern.is_match(line))
}

fn is_tool_exec_end(line: &str) -> bool {
    let trimmed = js::trim(line);
    trimmed == "```" || trimmed.is_empty()
}

fn should_ignore_streaming_line(line: &str) -> bool {
    let trimmed = js::trim(line);
    if trimmed.is_empty() {
        return false;
    }
    is_divider(trimmed) || trimmed.to_lowercase() == "tokens used" || is_noise_line(trimmed)
}

fn pluralize(count: usize, singular: &str, plural: &str) -> String {
    format!("{count} {}", if count == 1 { singular } else { plural })
}

static LOCAL_PATH_SEPARATOR: LazyLock<Regex> = LazyLock::new(|| pattern(r"[\\/]"));
static EXTENSION_AT_END: LazyLock<Regex> = LazyLock::new(|| pattern(r"\.(?i-u:[a-z0-9_-])+$"));

fn looks_like_path(line: &str) -> bool {
    LOCAL_PATH_SEPARATOR.is_match(line) || EXTENSION_AT_END.is_match(line)
}

static FAILURE: LazyLock<Regex> = LazyLock::new(|| {
    pattern(r"(?i-u:error|exception|fatal|failed|permission denied|not recognized|not found)")
});
static RG: LazyLock<Regex> = LazyLock::new(|| pattern(r"(?-u:\b)rg(?-u:\b)"));
static FILES_FLAG: LazyLock<Regex> = LazyLock::new(|| pattern(r"--files(?-u:\b)"));
static LISTING: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"(?-u:\b)(?:get-childitem|ls|dir)(?-u:\b)"));
static SEARCHING: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"(?-u:\b)(?:rg|grep|select-string|findstr)(?-u:\b)"));

fn summarize_tool_output(command: &str, output_lines: &[String]) -> (ToolStatus, String) {
    let lines: Vec<&str> = output_lines
        .iter()
        .map(|line| js::trim(line))
        .filter(|line| !line.is_empty())
        .collect();
    let Some(first) = lines.first() else {
        return (
            ToolStatus::Completed,
            "Completed with no output".to_string(),
        );
    };
    let lower_command = command.to_lowercase();
    if FAILURE.is_match(first) {
        return (ToolStatus::Failed, first.to_string());
    }
    let count = lines.len();
    if RG.is_match(&lower_command) && FILES_FLAG.is_match(&lower_command) {
        return (
            ToolStatus::Completed,
            format!("Found {}", pluralize(count, "file", "files")),
        );
    }
    if LISTING.is_match(&lower_command) {
        let noun = if lines.iter().all(|line| looks_like_path(line)) {
            ("item", "items")
        } else {
            ("line", "lines")
        };
        return (
            ToolStatus::Completed,
            format!("Listed {}", pluralize(count, noun.0, noun.1)),
        );
    }
    if SEARCHING.is_match(&lower_command) {
        return (
            ToolStatus::Completed,
            format!("Found {}", pluralize(count, "match", "matches")),
        );
    }
    if count == 1 {
        return (ToolStatus::Completed, first.to_string());
    }
    if lines.iter().all(|line| looks_like_path(line)) {
        return (
            ToolStatus::Completed,
            format!("Returned {}", pluralize(count, "path", "paths")),
        );
    }
    (
        ToolStatus::Completed,
        format!("Produced {} of output", pluralize(count, "line", "lines")),
    )
}

static FENCE_OPEN: LazyLock<Regex> = LazyLock::new(|| pattern(r"^[@S]*```"));
static FENCE_CLOSE: LazyLock<Regex> = LazyLock::new(|| pattern(r"^[@S]*```[@S]*$"));
static WHITESPACE_RUN: LazyLock<Regex> = LazyLock::new(|| pattern(r"[@S]+"));
static STATUS_LINE: LazyLock<Regex> = LazyLock::new(|| {
    pattern(r"^(?i-u:checking|scanning|searching|reading|loading|processing|analyzing|looking)[@S]")
});
static COMMAND_CLEANUPS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    patterns(&[
        r"^[@S]*[$>][@S]+",
        r"^[@S]*(?i-u:tool_call)[@S]*:[@S]*",
        r"^[@S]*```[@S]*",
        r"^[@S]*\[(?i-u:running|exec|executing):?[@S]*",
        r"\][@S]*$",
    ])
});

/// How long a partial assistant line waits before it is shown.
const PARTIAL_FLUSH_MS: Millis = 100.0;
/// How long an unclosed code fence is held before it is shown anyway.
const CODE_FENCE_TIMEOUT_MS: Millis = 3000.0;

/// A pending timer: when it is due, and the order it was set in, which breaks ties.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Timer {
    deadline: Millis,
    order: u64,
}

#[derive(Debug, Clone)]
struct ActiveTool {
    id: String,
    command: String,
    started_at: Millis,
    output_lines: Vec<String>,
}

/// Per-run state of the plain-transcript stream: sections, the tool being captured, the
/// code fence being held, and the partial line.
#[derive(Debug, Clone)]
pub struct CodexTranscriptStreamParser {
    pending: String,
    section: Section,
    emitted_assistant_line: bool,
    tool_counter: u64,
    active_tool: Option<ActiveTool>,
    partial_flush: Option<Timer>,
    pending_emitted_as_partial: bool,
    in_code_fence: bool,
    code_fence_buffer: Vec<String>,
    code_fence_timeout: Option<Timer>,
    timers_set: u64,
}

impl Default for CodexTranscriptStreamParser {
    fn default() -> CodexTranscriptStreamParser {
        CodexTranscriptStreamParser::new()
    }
}

impl CodexTranscriptStreamParser {
    /// A parser for one run.
    pub fn new() -> CodexTranscriptStreamParser {
        CodexTranscriptStreamParser {
            pending: String::new(),
            section: Section::Preamble,
            emitted_assistant_line: false,
            tool_counter: 0,
            active_tool: None,
            partial_flush: None,
            pending_emitted_as_partial: false,
            in_code_fence: false,
            code_fence_buffer: Vec::new(),
            code_fence_timeout: None,
            timers_set: 0,
        }
    }

    fn timer(&mut self, now: Millis, delay: Millis) -> Timer {
        self.timers_set += 1;
        Timer {
            deadline: now + delay,
            order: self.timers_set,
        }
    }

    /// When the earliest pending timer is due, if one is pending.
    pub fn next_deadline(&self) -> Option<Millis> {
        [self.partial_flush, self.code_fence_timeout]
            .into_iter()
            .flatten()
            .map(|timer| timer.deadline)
            .reduce(f64::min)
    }

    /// Runs every timer due by the clock's time, earliest first.
    pub fn poll(&mut self, clock: &dyn Clock, emit: &mut dyn FnMut(TranscriptEvent)) {
        let now = clock.now_ms();
        loop {
            let partial = self.partial_flush.filter(|timer| timer.deadline <= now);
            let fence = self
                .code_fence_timeout
                .filter(|timer| timer.deadline <= now);
            match (partial, fence) {
                (None, None) => return,
                (Some(partial), Some(fence))
                    if (fence.deadline, fence.order) < (partial.deadline, partial.order) =>
                {
                    self.fire_code_fence_timeout(emit);
                }
                (Some(_), _) => self.fire_partial_flush(emit),
                (None, Some(_)) => self.fire_code_fence_timeout(emit),
            }
        }
    }

    fn fire_partial_flush(&mut self, emit: &mut dyn FnMut(TranscriptEvent)) {
        self.partial_flush = None;
        if self.pending.is_empty() || self.section != Section::Assistant || self.in_code_fence {
            return;
        }
        let cleaned = strip_non_printable_controls(&strip_ansi(&self.pending));
        let cleaned = js::trim_end(&cleaned);
        if cleaned.is_empty() {
            return;
        }
        let chunk = if self.emitted_assistant_line {
            format!("\n{cleaned}")
        } else {
            cleaned.to_string()
        };
        emit(TranscriptEvent::AssistantDelta(chunk));
        self.emitted_assistant_line = true;
        self.pending_emitted_as_partial = true;
    }

    fn fire_code_fence_timeout(&mut self, emit: &mut dyn FnMut(TranscriptEvent)) {
        if self.in_code_fence && !self.code_fence_buffer.is_empty() {
            self.emit_code_fence(emit);
        }
        self.code_fence_timeout = None;
    }

    fn emit_code_fence(&mut self, emit: &mut dyn FnMut(TranscriptEvent)) {
        let block = self.code_fence_buffer.join("\n");
        let chunk = if self.emitted_assistant_line {
            format!("\n{block}")
        } else {
            block
        };
        emit(TranscriptEvent::AssistantDelta(chunk));
        self.emitted_assistant_line = true;
        self.code_fence_buffer.clear();
        self.in_code_fence = false;
    }

    fn emit_thinking(line: &str, emit: &mut dyn FnMut(TranscriptEvent)) {
        let cleaned = js::trim_end(line);
        if js::trim(cleaned).is_empty() {
            return;
        }
        emit(TranscriptEvent::ThinkingLine(cleaned.to_string()));
    }

    fn emit_assistant(&mut self, line: &str, now: Millis, emit: &mut dyn FnMut(TranscriptEvent)) {
        let cleaned = js::trim_end(line);
        if cleaned.is_empty() && !self.emitted_assistant_line {
            return;
        }

        if !self.in_code_fence && FENCE_OPEN.is_match(cleaned) {
            self.in_code_fence = true;
            self.code_fence_buffer = vec![cleaned.to_string()];
            self.code_fence_timeout = Some(self.timer(now, CODE_FENCE_TIMEOUT_MS));
            return;
        }

        if self.in_code_fence {
            self.code_fence_buffer.push(cleaned.to_string());
            if FENCE_CLOSE.is_match(cleaned) && self.code_fence_buffer.len() > 1 {
                self.code_fence_timeout = None;
                self.emit_code_fence(emit);
            }
            return;
        }

        let chunk = if self.emitted_assistant_line {
            format!("\n{cleaned}")
        } else {
            cleaned.to_string()
        };
        emit(TranscriptEvent::AssistantDelta(chunk));
        self.emitted_assistant_line = true;
    }

    fn finalize_active_tool(&mut self, clock: &dyn Clock, emit: &mut dyn FnMut(TranscriptEvent)) {
        let Some(tool) = self.active_tool.take() else {
            return;
        };
        let (status, summary) = summarize_tool_output(&tool.command, &tool.output_lines);
        emit(TranscriptEvent::ToolActivity(RunToolActivity {
            authorization: None,
            id: tool.id,
            command: tool.command,
            status,
            started_at: tool.started_at,
            completed_at: Tri::Value(clock.now_ms()),
            summary: Tri::Value(summary),
            output: None,
            output_truncated: None,
            stream_seq: None,
            details: ToolDetails::new(ToolKind::Command, None).into(),
        }));
    }

    fn start_tool_capture(
        &mut self,
        command: &str,
        clock: &dyn Clock,
        emit: &mut dyn FnMut(TranscriptEvent),
    ) {
        self.finalize_active_tool(clock, emit);
        self.tool_counter += 1;
        let tool = ActiveTool {
            id: format!("tool-{}", self.tool_counter),
            command: command.to_string(),
            started_at: clock.now_ms(),
            output_lines: Vec::new(),
        };
        emit(TranscriptEvent::ToolActivity(RunToolActivity {
            authorization: None,
            id: tool.id.clone(),
            command: tool.command.clone(),
            status: ToolStatus::Running,
            started_at: tool.started_at,
            completed_at: Tri::Absent,
            summary: Tri::Absent,
            output: None,
            output_truncated: None,
            stream_seq: None,
            details: ToolDetails::new(ToolKind::Command, None).into(),
        }));
        self.active_tool = Some(tool);
    }

    fn process_line(
        &mut self,
        raw_line: &str,
        clock: &dyn Clock,
        emit: &mut dyn FnMut(TranscriptEvent),
    ) {
        let line = strip_non_printable_controls(&strip_ansi(raw_line)).replace('\r', "");
        let trimmed = js::trim(&line);
        let lower = trimmed.to_lowercase();

        if self.section == Section::Postlude {
            return;
        }
        if lower == "tokens used" {
            self.section = Section::Postlude;
            return;
        }
        if lower == "task:" {
            self.section = Section::Task;
            return;
        }
        if is_assistant_label(&line) {
            self.section = Section::Assistant;
            return;
        }
        if lower == "user" {
            self.section = Section::User;
            return;
        }
        if should_ignore_streaming_line(&line) {
            return;
        }
        if self.section == Section::Task {
            if trimmed.is_empty() {
                self.section = Section::Preamble;
            }
            return;
        }

        // Inside tool output, lines are swallowed until the block ends; the reply then
        // resumes.
        if self.section == Section::ToolOutput {
            if is_tool_exec_end(&line) {
                self.finalize_active_tool(clock, emit);
                self.section = Section::Assistant;
                return;
            }
            if !trimmed.is_empty()
                && let Some(tool) = self.active_tool.as_mut()
            {
                tool.output_lines.push(line.clone());
            }
            return;
        }

        if self.section == Section::Assistant {
            if is_tool_exec_start(&line) {
                let command = COMMAND_CLEANUPS
                    .iter()
                    .fold(trimmed.to_string(), |text, pattern| {
                        pattern.replace(&text, "").into_owned()
                    });
                if !command.is_empty() {
                    self.start_tool_capture(&command, clock, emit);
                }
                self.section = Section::ToolOutput;
                return;
            }
            self.emit_assistant(&line, clock.now_ms(), emit);
            return;
        }

        if trimmed.is_empty() {
            return;
        }

        // A long line of prose before any label is taken as the reply, for tools that do
        // not print an assistant label.
        if self.section == Section::Preamble
            && js::utf16_len(trimmed) > 40
            && WHITESPACE_RUN.find_iter(trimmed).count() >= 4
            && !is_noise_line(trimmed)
            && !is_tool_exec_start(&line)
            && !STATUS_LINE.is_match(trimmed)
        {
            self.section = Section::Assistant;
            self.emit_assistant(&line, clock.now_ms(), emit);
            return;
        }

        Self::emit_thinking(&line, emit);
    }

    /// Takes the next chunk of transcript text. Complete lines are classified at once; a
    /// partial assistant line is shown after 100 ms unless more text arrives first.
    pub fn feed(&mut self, chunk: &str, clock: &dyn Clock, emit: &mut dyn FnMut(TranscriptEvent)) {
        self.poll(clock, emit);
        self.pending_emitted_as_partial = false;

        self.pending.push_str(chunk);
        let normalized = normalize_line_breaks(&self.pending).into_owned();
        let mut lines: Vec<&str> = normalized.split('\n').collect();
        self.pending = lines.pop().unwrap_or("").to_string();
        for line in lines {
            self.process_line(line, clock, emit);
        }

        self.partial_flush = None;
        if !self.pending.is_empty() && self.section == Section::Assistant && !self.in_code_fence {
            self.partial_flush = Some(self.timer(clock.now_ms(), PARTIAL_FLUSH_MS));
        }
    }

    /// Ends the stream: shows a held code fence, classifies the last partial line unless it
    /// was already shown, and completes a tool still being captured.
    pub fn flush(&mut self, clock: &dyn Clock, emit: &mut dyn FnMut(TranscriptEvent)) {
        self.poll(clock, emit);
        self.partial_flush = None;
        self.code_fence_timeout = None;

        if self.in_code_fence && !self.code_fence_buffer.is_empty() {
            self.emit_code_fence(emit);
        }

        if !self.pending.is_empty() {
            if !self.pending_emitted_as_partial {
                let pending = std::mem::take(&mut self.pending);
                self.process_line(&pending, clock, emit);
            }
            self.pending.clear();
            self.pending_emitted_as_partial = false;
        }
        self.finalize_active_tool(clock, emit);
    }
}

fn trim_blank_edges(lines: &[String]) -> Vec<String> {
    let mut start = 0;
    let mut end = lines.len();
    while start < end && js::trim(&lines[start]).is_empty() {
        start += 1;
    }
    while end > start && js::trim(&lines[end - 1]).is_empty() {
        end -= 1;
    }
    lines[start..end].to_vec()
}

fn strip_tool_output_blocks(lines: &[String]) -> Vec<String> {
    let mut visible = Vec::new();
    let mut in_tool_output = false;
    for line in lines {
        if in_tool_output {
            if is_tool_exec_end(line) {
                in_tool_output = false;
            }
            continue;
        }
        if is_tool_exec_start(line) {
            in_tool_output = true;
            continue;
        }
        visible.push(line.clone());
    }
    visible
}

fn dedupe_trailing_repeat(lines: Vec<String>) -> Vec<String> {
    if lines.len() < 2 {
        return lines;
    }
    let mut deduped: Vec<String> = Vec::with_capacity(lines.len());
    for line in lines {
        if deduped.last() == Some(&line) && !js::trim(&line).is_empty() {
            continue;
        }
        deduped.push(line);
    }
    deduped
}

fn extract_labeled_assistant_block(lines: &[String]) -> Vec<String> {
    for index in (0..lines.len()).rev() {
        let label = js::trim(&lines[index]).to_lowercase();
        if label != "codex" && label != "assistant" {
            continue;
        }
        let mut block = Vec::new();
        for line in &lines[index + 1..] {
            let normalized = js::trim(line).to_lowercase();
            if normalized == "user" || normalized == "codex" || normalized == "assistant" {
                break;
            }
            if normalized.starts_with("tokens used") {
                break;
            }
            if is_divider(line) {
                continue;
            }
            if has_noise_prefix(&normalized) {
                break;
            }
            block.push(line.clone());
        }
        let cleaned = trim_blank_edges(&strip_tool_output_blocks(&block));
        if !cleaned.is_empty() {
            return dedupe_trailing_repeat(cleaned);
        }
    }
    Vec::new()
}

fn without_noise(lines: Vec<String>) -> Vec<String> {
    lines
        .into_iter()
        .filter(|line| js::trim(line).is_empty() || !is_noise_line(line))
        .collect()
}

/// For tools that echo the whole wrapped prompt without a label: what follows the last
/// `Task:` line and the prompt text after it.
fn extract_after_task_section(lines: &[String]) -> Vec<String> {
    let Some(task_index) = lines
        .iter()
        .rposition(|line| js::trim(line).to_lowercase() == "task:")
    else {
        return Vec::new();
    };
    let mut index = task_index + 1;
    while index < lines.len() && !js::trim(&lines[index]).is_empty() {
        index += 1;
    }
    while index < lines.len() && js::trim(&lines[index]).is_empty() {
        index += 1;
    }
    let filtered = trim_blank_edges(&without_noise(strip_tool_output_blocks(&lines[index..])));
    dedupe_trailing_repeat(filtered)
}

/// Turns a complete plain transcript into the assistant's reply: a labeled block when there
/// is one, else what follows the echoed task, else everything that is not noise.
pub fn sanitize_codex_transcript(raw: &str) -> String {
    let lines = normalize_lines(raw);

    let labeled = extract_labeled_assistant_block(&lines);
    if !labeled.is_empty() {
        return js::trim(&labeled.join("\n")).to_string();
    }

    let after_task = extract_after_task_section(&lines);
    if !after_task.is_empty() {
        return js::trim(&after_task.join("\n")).to_string();
    }

    let filtered = trim_blank_edges(&without_noise(strip_tool_output_blocks(&lines)));
    if filtered.is_empty() {
        return "Codex completed successfully, but no assistant response text was detected."
            .to_string();
    }
    js::trim(&dedupe_trailing_repeat(filtered).join("\n")).to_string()
}
