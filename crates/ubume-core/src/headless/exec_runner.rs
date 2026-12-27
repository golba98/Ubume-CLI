//! Runs one provider turn without the terminal UI and maps it onto stdout, stderr and an exit
//! code.
//!
//! This is the lowest headless layer. It knows nothing about sessions or the JSON envelope:
//! [`super::saved_exec`] wraps it with persistence, and [`super::commands`] with output
//! formatting. It never prompts. Tool-approval requests are denied unless the caller's
//! observer approves them, so a run can never block waiting for a person.
//!
//! Guarantees:
//! - The result settles exactly once: on the final response, an error, an approval denial or
//!   an interrupt. Reports that arrive afterwards are ignored, so nothing is written to
//!   stdout after the result is decided.
//! - The provider is cancelled at most once, and [`run_headless_exec`] returns only after the
//!   provider reports its subprocess stopped, so no child process outlives the call.
//! - The interrupt callback is always removed from the signal before returning.
//! - Locks are never held while the provider is cancelled, because a provider may report from
//!   inside its cancellation.

use std::collections::HashSet;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};

use crate::cancel::CancelToken;
use crate::config::launch_args::LaunchArgs;
use crate::config::layered_config::{
    LayeredConfigResult, ResolveLayeredConfigOptions, resolve_layered_config,
};
use crate::config::runtime_config::{merge_runtime_config, resolve_runtime_config};
use crate::config::runtime_types::{PartialRuntimeConfig, ResolvedRuntimeConfig};
use crate::headless::command_result::{CommandFailure, CommandIo, OutputStream, exit_code};
use crate::headless::context::{
    HeadlessExecutionContext, ResolveExecutionContextOptions, resolve_execution_context,
};
use crate::headless::exec_args::PromptPolicy;
use crate::headless::exec_output::{
    format_diagnostic_text, format_runtime_startup, format_tool_activity,
    is_process_termination_noise, sanitize_assistant_text, should_suppress_assistant_chunk,
    write_diagnostic,
};
use crate::headless::exec_timing::{HeadlessExecTiming, TimingValue};
use crate::provider_launcher::types::ProviderId;
use crate::provider_runtime::registry::ProviderRegistry;
use crate::provider_runtime::types::PromptPolicy as ProviderPromptPolicy;
use crate::providers::codex_json_stream::is_file_change_row;
use crate::providers::codex_transcript::is_noise_line;
use crate::providers::types::{
    BackendProgressUpdate, BackendProvider, BackendRunOptions, BenchmarkEvent, ProviderEvent,
    ProviderEventKind, ProviderRunControl, RunHandlers, SharedRunHandlers, ToolApprovalDecision,
    ToolApprovalRequest, ToolApprovalResult,
};
use crate::session::conversation::to_provider_conversation_history;
use crate::session::types::{RunProgressSource, RunToolActivity};
use crate::workspace::conversation_store::{
    ConversationContextCheckpoint, ConversationRecord, LocalHarnessSessionMetadata,
    NativeSessionReference,
};
use crate::workspace::project_instructions::{
    ProjectInstructionsLoadResult, load_project_instructions,
};
use crate::workspace::workspace_root::resolve_workspace_root;
use ubume_text::js;

/// Exit code when the provider cannot run, or a tool approval was denied.
pub const HEADLESS_EXEC_PROVIDER_UNAVAILABLE: i32 = exit_code::UNAVAILABLE;
/// Exit code when the provider reported an error.
pub const HEADLESS_EXEC_RUN_FAILED: i32 = exit_code::FAILED;

const APPROVAL_DENIED_MESSAGE: &str = "This tool requires interactive approval. Use the TUI or configure an explicit approval policy.";

/// Observers of the sanitised stream, which the saved-run layer uses for persistence.
///
/// They see the same filtered text that is written to stdout. Every method defaults to doing
/// nothing; [`RunObserver::handles`] says which optional kinds the observer listens for, as a
/// provider may behave differently when nobody listens.
pub trait RunObserver: Send + Sync {
    /// New assistant text, as written to stdout.
    fn assistant_delta(&self, _chunk: &str) {}
    /// The sanitised final response.
    fn response(&self, _text: &str) {}
    /// A progress update of a run that has not settled.
    fn progress(&self, _update: &BackendProgressUpdate) {}
    /// A tool update of a run that has not settled.
    fn tool_activity(&self, _activity: &RunToolActivity) {}
    /// A rolling-memory checkpoint of a local model.
    fn local_context_checkpoint(&self, _checkpoint: &ConversationContextCheckpoint) {}
    /// A native session of the provider's own tool.
    fn native_session(&self, _reference: &NativeSessionReference) {}
    /// Resume data for the local harness; none invalidates the named session.
    fn local_harness_session(&self, _session: Option<&LocalHarnessSessionMetadata>, _id: &str) {}
    /// The run's control.
    fn run_control(&self, _control: &ProviderRunControl) {}
    /// A phase boundary of the provider's task.
    fn execution_diagnostic(
        &self,
        _event: &crate::provider_runtime::execution::ExecutionDiagnostic,
    ) {
    }
    /// Decides a tool approval; `None` denies.
    fn tool_approval(&self, _request: &ToolApprovalRequest) -> Option<ToolApprovalResult> {
        None
    }
    /// Whether this observer listens for `kind` (only the optional kinds are asked).
    fn handles(&self, _kind: ProviderEventKind) -> bool {
        false
    }
}

/// What one headless turn is asked to do.
#[derive(Default)]
pub struct HeadlessExecOptions {
    /// The exact prompt to send (attachments already expanded by the caller).
    pub prompt: String,
    /// The options as the interactive launcher would have parsed them.
    pub launch_args: LaunchArgs,
    /// Defaults to the detected workspace root.
    pub workspace_root: Option<String>,
    /// The phase timing sink, which also enables the provider's benchmark reports.
    pub benchmark_diagnostics: Option<Arc<HeadlessExecTiming>>,
    /// `Raw` sends the prompt verbatim; `Wrapped` adds project instructions. Default `Raw`.
    pub prompt_policy: Option<PromptPolicy>,
    /// An explicit `--provider`.
    pub provider_id: Option<String>,
    /// The conversation being continued; its messages become the provider's history.
    pub saved: Option<ConversationRecord>,
    /// Cancelling settles the run with exit code 130 and cancels the provider.
    pub signal: Option<CancelToken>,
    /// Observers of the stream.
    pub handlers: Option<Arc<dyn RunObserver>>,
    /// A context the caller already resolved.
    pub context: Option<Arc<HeadlessExecutionContext>>,
}

/// How one turn ended.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HeadlessExecResult {
    /// 0 on a response, 1 on a provider error, 3 when the provider cannot run or an approval
    /// was denied, 130 when interrupted.
    pub exit_code: i32,
    /// The final response if one arrived, else whatever streamed before the run settled.
    pub text: Option<String>,
    /// Why the run failed.
    pub error: Option<String>,
}

type WorkspaceRootFn = Box<dyn Fn() -> String + Send + Sync>;
type LayeredConfigFn = Box<dyn Fn(&str, &LaunchArgs) -> LayeredConfigResult + Send + Sync>;
type BackendProviderFn = Box<dyn Fn(&str) -> Arc<dyn BackendProvider> + Send + Sync>;
type ProjectInstructionsFn = Box<dyn Fn(&str) -> ProjectInstructionsLoadResult + Send + Sync>;

/// Replacements for the pieces of preparation, so tests can run without a real setup. When
/// `get_backend_provider` is set, the full context (which reads real configuration and checks
/// executables) is not resolved. Production code leaves every field empty.
#[derive(Default)]
pub struct HeadlessExecDependencies {
    /// Finds the workspace when the options do not name one.
    pub resolve_workspace_root: Option<WorkspaceRootFn>,
    /// Loads the layered configuration.
    pub resolve_layered_config: Option<LayeredConfigFn>,
    /// Makes the provider for a provider id.
    pub get_backend_provider: Option<BackendProviderFn>,
    /// Loads the project instructions.
    pub load_project_instructions: Option<ProjectInstructionsFn>,
}

// ─── Preparation ─────────────────────────────────────────────────────────────────────────

struct RunInputs {
    workspace_root: String,
    context: Option<Arc<HeadlessExecutionContext>>,
    layered: LayeredConfigResult,
    runtime: ResolvedRuntimeConfig,
    prompt_policy: PromptPolicy,
    instructions: ProjectInstructionsLoadResult,
    provider: Arc<dyn BackendProvider>,
}

fn mark(timing: Option<&Arc<HeadlessExecTiming>>, phase: &str, fields: &[(&str, TimingValue)]) {
    if let Some(timing) = timing {
        timing.mark(phase, fields);
    }
}

/// Resolves the workspace, configuration, runtime, project instructions and provider, marking a
/// timing phase after each step.
fn resolve_run_inputs(
    registry: &ProviderRegistry,
    options: &HeadlessExecOptions,
    deps: &HeadlessExecDependencies,
) -> Result<RunInputs, CommandFailure> {
    let host = registry.host();
    let timing = options.benchmark_diagnostics.as_ref();
    let prompt_policy = options.prompt_policy.unwrap_or(PromptPolicy::Raw);

    mark(timing, "run_headless_start", &[]);
    let workspace_root = match (&options.workspace_root, &deps.resolve_workspace_root) {
        (Some(root), _) => root.clone(),
        (None, Some(resolve)) => resolve(),
        (None, None) => resolve_workspace_root(host),
    };
    mark(
        timing,
        "workspace_resolved",
        &[("workspace_root", workspace_root.as_str().into())],
    );

    let context = match &options.context {
        Some(context) => Some(Arc::clone(context)),
        None if deps.get_backend_provider.is_some() => None,
        None => Some(Arc::new(resolve_execution_context(
            registry,
            &workspace_root,
            &options.launch_args,
            ResolveExecutionContextOptions {
                provider_id: options.provider_id.clone(),
                saved: options.saved.as_ref(),
                inspect: false,
            },
        )?)),
    };
    let layered = match (&context, &deps.resolve_layered_config) {
        (Some(context), _) => context.layered.clone(),
        (None, Some(resolve)) => resolve(&workspace_root, &options.launch_args),
        (None, None) => resolve_layered_config(
            host,
            ResolveLayeredConfigOptions {
                workspace_root: &workspace_root,
                launch_args: &options.launch_args,
            },
        ),
    };
    mark(timing, "layered_config_loaded", &[]);

    // Headless runs cannot stop for plan review, so plan mode is forced off.
    let runtime = match &context {
        Some(context) => context.runtime.clone(),
        None => resolve_runtime_config(
            &merge_runtime_config(
                &layered.runtime,
                &PartialRuntimeConfig {
                    plan_mode: Some(false),
                    ..PartialRuntimeConfig::default()
                },
                host.platform,
            ),
            host.platform,
        ),
    };
    mark(
        timing,
        "runtime_config_resolved",
        &[
            ("effective_model", runtime.model.as_str().into()),
            (
                "effective_reasoning_effort",
                runtime.reasoning_level.as_str().into(),
            ),
            ("prompt_policy", prompt_policy.id().into()),
        ],
    );

    // Raw policy sends the prompt byte for byte, so instructions are not even read.
    let instructions = if prompt_policy == PromptPolicy::Wrapped {
        match &deps.load_project_instructions {
            Some(load) => load(&workspace_root),
            None => load_project_instructions(&workspace_root, host.flavor()),
        }
    } else {
        ProjectInstructionsLoadResult::Missing
    };
    let (loaded, path, characters) = match &instructions {
        ProjectInstructionsLoadResult::Loaded { instructions } => (
            true,
            TimingValue::Text(instructions.path.clone()),
            js::utf16_len(&instructions.content),
        ),
        ProjectInstructionsLoadResult::Error { path, .. } => {
            (false, TimingValue::Text(path.clone()), 0)
        }
        ProjectInstructionsLoadResult::Missing => (false, TimingValue::Null, 0),
    };
    mark(
        timing,
        "project_instructions_resolved",
        &[
            (
                "whether_project_instructions_loaded",
                TimingValue::Bool(loaded),
            ),
            ("project_instructions_path", path),
            (
                "project_instructions_character_count",
                TimingValue::Number(characters as f64),
            ),
        ],
    );

    let provider: Arc<dyn BackendProvider> = match (&context, &deps.get_backend_provider) {
        (Some(context), _) => Arc::clone(&context.provider),
        (None, Some(get)) => get(&runtime.provider),
        (None, None) => registry.codex_backend(),
    };
    mark(
        timing,
        "provider_created",
        &[
            ("provider_id", provider.id().into()),
            ("provider_label", provider.label().into()),
        ],
    );

    Ok(RunInputs {
        workspace_root,
        context,
        layered,
        runtime,
        prompt_policy,
        instructions,
        provider,
    })
}

/// Writes the startup line plus any configuration or instruction-loading warnings to stderr.
fn report_startup(stderr: &OutputStream, inputs: &RunInputs) {
    let backend_kind = inputs
        .context
        .as_ref()
        .map(|context| context.route.backend_kind.id());
    write_diagnostic(
        stderr,
        "startup",
        &format_runtime_startup(
            &inputs.runtime,
            &inputs.workspace_root,
            inputs.provider.as_ref(),
            backend_kind,
        ),
    );
    let ignored = &inputs.layered.diagnostics.ignored_entries;
    if !ignored.is_empty() {
        write_diagnostic(stderr, "config", &format!("ignored {}", ignored.join("; ")));
    }
    if let ProjectInstructionsLoadResult::Error { path, message } = &inputs.instructions {
        write_diagnostic(
            stderr,
            "config",
            &format!("could not load project instructions at {path}: {message}"),
        );
    }
}

// ─── Streaming ───────────────────────────────────────────────────────────────────────────

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Default)]
struct RunState {
    result: Option<HeadlessExecResult>,
    streamed_text: String,
    final_text: String,
    tool_activity_ids: HashSet<String>,
    reasoning_ids: HashSet<String>,
    control: Option<ProviderRunControl>,
}

impl RunState {
    /// Decides the result; the first call wins.
    fn settle(&mut self, exit_code: i32, error: Option<String>) -> bool {
        if self.result.is_some() {
            return false;
        }
        let text = if self.final_text.is_empty() {
            self.streamed_text.clone()
        } else {
            self.final_text.clone()
        };
        self.result = Some(HeadlessExecResult {
            exit_code,
            text: Some(text),
            error: error.filter(|error| !error.is_empty()),
        });
        true
    }
}

/// Everything the run's threads share: the state, a way to wait for its result, and the
/// provider's cancel token (which may not exist yet).
struct Shared {
    state: Mutex<RunState>,
    settled: Condvar,
    provider_cancel: Mutex<ProviderCancel>,
}

#[derive(Default)]
struct ProviderCancel {
    token: Option<CancelToken>,
    canceled: bool,
}

impl Shared {
    fn settle(&self, exit_code: i32, error: Option<String>) {
        if lock(&self.state).settle(exit_code, error) {
            self.settled.notify_all();
        }
    }

    /// Cancels the provider, at most once; a no-op before `run` has returned its token. Must
    /// not be called with the state locked.
    fn cancel_provider(&self) {
        let token = {
            let mut cancel = lock(&self.provider_cancel);
            match cancel.token.clone() {
                Some(token) if !cancel.canceled => {
                    cancel.canceled = true;
                    Some(token)
                }
                _ => None,
            }
        };
        if let Some(token) = token {
            token.cancel();
        }
    }

    /// Cancels first, so the provider starts tearing down, then settles, so that output it
    /// emits while stopping is ignored.
    fn interrupt(&self) {
        if lock(&self.state).result.is_some() {
            return;
        }
        self.cancel_provider();
        self.settle(exit_code::INTERRUPTED, Some("Run interrupted.".to_string()));
    }
}

/// The provider's side of the run: assistant text goes to stdout; progress, tool activity and
/// errors go to stderr; each report is forwarded to the matching observer.
struct ExecHandlers {
    shared: Arc<Shared>,
    io: CommandIo,
    observer: Option<Arc<dyn RunObserver>>,
    timing: Option<Arc<HeadlessExecTiming>>,
    prompt_length: usize,
}

impl ExecHandlers {
    fn benchmark(&self, event: &BenchmarkEvent) {
        let Some(timing) = &self.timing else {
            return;
        };
        match event {
            BenchmarkEvent::ProviderPrepStart => timing.mark("provider_prep_start", &[]),
            BenchmarkEvent::ProviderPrepComplete => timing.mark("provider_prep_complete", &[]),
            BenchmarkEvent::ProviderPromptPrepared {
                policy,
                character_count,
            } => timing.mark(
                "provider_prompt_prepared",
                &[
                    ("prompt_policy", policy.id().into()),
                    (
                        "prompt_character_count_before_wrapping",
                        TimingValue::Number(self.prompt_length as f64),
                    ),
                    (
                        "prompt_character_count_after_wrapping",
                        TimingValue::Number(*character_count as f64),
                    ),
                ],
            ),
            BenchmarkEvent::CodexProcessSpawned { executable, argv } => {
                let mut parts = vec![executable.as_str()];
                parts.extend(argv.iter().map(String::as_str));
                timing.mark(
                    "codex_process_spawned",
                    &[("codex_argv_preview", parts.join(" ").into())],
                );
            }
            BenchmarkEvent::FirstStdout(observed) => timing.mark(
                "first_stdout",
                &[("observed", TimingValue::Bool(observed.unwrap_or(true)))],
            ),
            BenchmarkEvent::FirstStderr(observed) => timing.mark(
                "first_stderr",
                &[("observed", TimingValue::Bool(observed.unwrap_or(true)))],
            ),
            BenchmarkEvent::CodexProcessExit(code) => timing.mark(
                "codex_process_exit",
                &[(
                    "exit_code",
                    code.map_or(TimingValue::Null, |code| TimingValue::Number(code as f64)),
                )],
            ),
            BenchmarkEvent::CleanupStart => timing.mark("cleanup_start", &[]),
            BenchmarkEvent::CleanupComplete { skipped } => timing.mark(
                "cleanup_complete",
                &[("skipped", TimingValue::Bool(*skipped))],
            ),
        }
    }

    fn assistant_delta(&self, chunk: &str) {
        let safe = sanitize_assistant_text(chunk);
        if should_suppress_assistant_chunk(&safe) || safe.is_empty() {
            return;
        }
        let mut state = lock(&self.shared.state);
        if state.result.is_some() {
            return;
        }
        state.streamed_text.push_str(&safe);
        if let Some(observer) = &self.observer {
            observer.assistant_delta(&safe);
        }
        self.io.stdout.write(&safe);
    }

    fn progress(&self, update: &BackendProgressUpdate) {
        let mut state = lock(&self.shared.state);
        if state.result.is_some() {
            return;
        }
        if let Some(observer) = &self.observer {
            observer.progress(update);
        }
        // Reasoning events replace a live row in the terminal UI; printing each cumulative
        // snapshot here would be quadratic output and leak raw model reasoning into logs.
        if update.source == RunProgressSource::Reasoning {
            if state.reasoning_ids.insert(update.id.clone()) {
                write_diagnostic(&self.io.stderr, "reasoning", "Model is thinking.");
            }
            return;
        }
        let safe = format_diagnostic_text(&update.text);
        if safe.is_empty() || is_noise_line(&safe) || is_process_termination_noise(&safe) {
            return;
        }
        // Tool rows are reported as tool activity; skip progress that echoes them.
        if update.source == RunProgressSource::Tool && state.tool_activity_ids.contains(&update.id)
        {
            return;
        }
        write_diagnostic(&self.io.stderr, update.source.id(), &safe);
    }

    fn tool_activity(&self, activity: &RunToolActivity) {
        let mut state = lock(&self.shared.state);
        if state.result.is_some() {
            return;
        }
        if let Some(observer) = &self.observer {
            observer.tool_activity(activity);
        }
        // The row of a file change is Ubume's own: nothing is printed for it, and the
        // progress line that says the same is not held back.
        if is_file_change_row(activity) {
            return;
        }
        state.tool_activity_ids.insert(activity.id.clone());
        write_diagnostic(&self.io.stderr, "tool", &format_tool_activity(activity));
    }

    fn response(&self, response: &str) {
        let mut state = lock(&self.shared.state);
        if state.result.is_some() {
            return;
        }
        let safe = sanitize_assistant_text(response);
        state.final_text.clone_from(&safe);
        // Keep stdout a faithful copy of the answer: print only the unstreamed suffix when the
        // final text extends the stream. If the provider rewrote the answer, print the final
        // text on a new line after the draft.
        if let Some(rest) = safe.strip_prefix(state.streamed_text.as_str()) {
            self.io.stdout.write(rest);
        } else if !safe.is_empty() && safe != state.streamed_text {
            let separator = if state.streamed_text.is_empty() {
                ""
            } else {
                "\n"
            };
            self.io.stdout.write(&format!("{separator}{safe}"));
        }
        if let Some(observer) = &self.observer {
            observer.response(&safe);
        }
        state.settle(exit_code::OK, None);
        drop(state);
        self.shared.settled.notify_all();
    }

    fn error(&self, message: &str, raw_output: Option<&str>) {
        let details = [Some(message), raw_output]
            .into_iter()
            .flatten()
            .filter(|value| !js::trim(value).is_empty())
            .collect::<Vec<_>>()
            .join("\n");
        let details = if details.is_empty() {
            "Provider run failed.".to_string()
        } else {
            details
        };
        write_diagnostic(&self.io.stderr, "error", &details);
        self.shared.settle(HEADLESS_EXEC_RUN_FAILED, Some(details));
    }
}

impl RunHandlers for ExecHandlers {
    fn event(&self, event: ProviderEvent) {
        match event {
            ProviderEvent::RunControl(control) => {
                lock(&self.shared.state).control = Some(control.clone());
                if let Some(observer) = &self.observer {
                    observer.run_control(&control);
                }
            }
            ProviderEvent::AssistantDelta(chunk) => self.assistant_delta(&chunk),
            ProviderEvent::Progress(update) => self.progress(&update),
            ProviderEvent::ToolActivity(activity) => self.tool_activity(&activity),
            ProviderEvent::FinalAnswerObserved(response) => mark(
                self.timing.as_ref(),
                "final_answer_observed",
                &[(
                    "final_answer_character_count",
                    TimingValue::Number(js::utf16_len(&response) as f64),
                )],
            ),
            ProviderEvent::Response(response) => self.response(&response),
            ProviderEvent::Error {
                message,
                raw_output,
                ..
            } => self.error(&message, raw_output.as_deref()),
            ProviderEvent::ExecutionDiagnostic(event) => {
                mark(
                    self.timing.as_ref(),
                    &format!("provider_{}", event.phase),
                    &[
                        ("provider_id", event.provider_id.as_str().into()),
                        ("run_id", event.run_id.as_str().into()),
                        ("provider_elapsed_ms", TimingValue::Number(event.elapsed_ms)),
                    ],
                );
                if let Some(observer) = &self.observer {
                    observer.execution_diagnostic(&event);
                }
            }
            ProviderEvent::LocalContextCheckpoint(checkpoint) => {
                if let Some(observer) = &self.observer {
                    observer.local_context_checkpoint(&checkpoint);
                }
            }
            ProviderEvent::NativeSession(reference) => {
                if let Some(observer) = &self.observer {
                    observer.native_session(&reference);
                }
            }
            ProviderEvent::LocalHarnessSession {
                session,
                session_id,
            } => {
                if let Some(observer) = &self.observer {
                    observer.local_harness_session(session.as_ref(), &session_id);
                }
            }
            ProviderEvent::Benchmark(event) => self.benchmark(&event),
            ProviderEvent::GenerationMetadata(_)
            | ProviderEvent::ContextUsage(_)
            | ProviderEvent::ProcessLifecycle(_) => {}
        }
    }

    fn handles(&self, kind: ProviderEventKind) -> bool {
        match kind {
            ProviderEventKind::ExecutionDiagnostic
            | ProviderEventKind::RunControl
            | ProviderEventKind::Progress
            | ProviderEventKind::AssistantDelta
            | ProviderEventKind::FinalAnswerObserved
            | ProviderEventKind::ToolActivity
            | ProviderEventKind::ToolApproval => true,
            ProviderEventKind::LocalContextCheckpoint
            | ProviderEventKind::NativeSession
            | ProviderEventKind::LocalHarnessSession => self
                .observer
                .as_ref()
                .is_some_and(|observer| observer.handles(kind)),
            ProviderEventKind::Benchmark => self.timing.as_ref().is_some_and(|t| t.enabled()),
            ProviderEventKind::GenerationMetadata
            | ProviderEventKind::ContextUsage
            | ProviderEventKind::ProcessLifecycle => false,
        }
    }

    fn tool_approval(
        &self,
        request: ToolApprovalRequest,
        _withdrawn: &CancelToken,
    ) -> ToolApprovalResult {
        let decision = self
            .observer
            .as_ref()
            .and_then(|observer| observer.tool_approval(&request))
            .unwrap_or(ToolApprovalResult::Decision(ToolApprovalDecision::Deny));
        if decision == ToolApprovalResult::Decision(ToolApprovalDecision::Deny) {
            write_diagnostic(&self.io.stderr, "approval", APPROVAL_DENIED_MESSAGE);
            // Settle before cancelling, so that the provider's teardown reports see a settled
            // run and are ignored.
            self.shared.settle(
                HEADLESS_EXEC_PROVIDER_UNAVAILABLE,
                Some(APPROVAL_DENIED_MESSAGE.to_string()),
            );
            self.shared.cancel_provider();
        }
        decision
    }
}

// ─── Runner ──────────────────────────────────────────────────────────────────────────────

fn provider_prompt_policy(policy: PromptPolicy) -> ProviderPromptPolicy {
    match policy {
        PromptPolicy::Raw => ProviderPromptPolicy::Raw,
        PromptPolicy::Wrapped => ProviderPromptPolicy::Wrapped,
    }
}

/// Executes one non-interactive provider turn.
///
/// Streams sanitised assistant text to `io.stdout` and `[ubume exec]` diagnostics to
/// `io.stderr`. It never writes the trailing newline or the JSON envelope; the command layer
/// owns those.
///
/// Provider failures are reported in the result, not as errors. A signal that is already
/// cancelled settles the run at once, without starting the provider.
///
/// # Errors
/// A command error only while the route is resolved, before the provider starts.
pub fn run_headless_exec(
    registry: &ProviderRegistry,
    options: &HeadlessExecOptions,
    io: &CommandIo,
    deps: &HeadlessExecDependencies,
) -> Result<HeadlessExecResult, CommandFailure> {
    let inputs = resolve_run_inputs(registry, options, deps)?;
    report_startup(&io.stderr, &inputs);

    let shared = Arc::new(Shared {
        state: Mutex::new(RunState::default()),
        settled: Condvar::new(),
        provider_cancel: Mutex::new(ProviderCancel::default()),
    });
    let interrupt_id = options.signal.as_ref().map(|signal| {
        let shared = Arc::clone(&shared);
        signal.on_cancel(move || shared.interrupt())
    });
    let remove_interrupt = || {
        if let (Some(signal), Some(id)) = (&options.signal, interrupt_id) {
            signal.remove(id);
        }
    };
    if options
        .signal
        .as_ref()
        .is_some_and(CancelToken::is_cancelled)
    {
        shared.interrupt();
        remove_interrupt();
        return Ok(lock(&shared.state).result.clone().unwrap_or_default());
    }

    let instructions = match &inputs.instructions {
        ProjectInstructionsLoadResult::Loaded { instructions } => Some(instructions.clone()),
        _ => None,
    };
    let provider_id = inputs
        .context
        .as_ref()
        .map(|context| context.route.provider_id);
    let conversation_history = options.saved.as_ref().map(|saved| {
        // Local and Mistral replay their own tool context; summaries would duplicate it.
        to_provider_conversation_history(
            &saved.messages,
            provider_id != Some(ProviderId::Local) && provider_id != Some(ProviderId::Mistral),
        )
    });
    let handlers: SharedRunHandlers = Arc::new(ExecHandlers {
        shared: Arc::clone(&shared),
        io: io.clone(),
        observer: options.handlers.clone(),
        timing: options.benchmark_diagnostics.clone(),
        prompt_length: js::utf16_len(&options.prompt),
    });
    let token = inputs.provider.run(
        &options.prompt,
        BackendRunOptions {
            runtime: inputs.runtime.clone(),
            workspace_root: inputs.workspace_root.clone(),
            project_instructions: instructions,
            prompt_policy: Some(provider_prompt_policy(inputs.prompt_policy)),
            run_intent: None,
            approval_surface: None,
            conversation_history,
            native_sessions: None,
            local_context_checkpoint: options
                .saved
                .as_ref()
                .and_then(|saved| saved.metadata.local_context_checkpoint.clone()),
            image_attachments: None,
        },
        handlers,
    );
    let Some(token) = token else {
        remove_interrupt();
        write_diagnostic(
            &io.stderr,
            "error",
            &format!(
                "{} is unavailable for headless execution.",
                inputs.provider.label()
            ),
        );
        return Ok(HeadlessExecResult {
            exit_code: HEADLESS_EXEC_PROVIDER_UNAVAILABLE,
            text: None,
            error: None,
        });
    };
    lock(&shared.provider_cancel).token = Some(token);
    // The signal may have fired while `run` was starting, before there was a token to cancel.
    if options
        .signal
        .as_ref()
        .is_some_and(CancelToken::is_cancelled)
    {
        shared.cancel_provider();
    }

    let result = {
        let mut state = lock(&shared.state);
        loop {
            if let Some(result) = &state.result {
                break result.clone();
            }
            state = shared
                .settled
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
    };

    remove_interrupt();
    // Always cancel the provider, even after a normal response, so that its subprocess
    // teardown runs on every path. `stopped` is set once that is complete.
    shared.cancel_provider();
    let control = lock(&shared.state).control.clone();
    if let Some(control) = control {
        control.stopped.wait();
    }
    Ok(result)
}
