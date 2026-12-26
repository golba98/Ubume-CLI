//! One Antigravity run: the `agy` command line for a request, its streamed output turned into
//! run events, and the retries an older or forgetful CLI needs. Cancelling keeps the run
//! alive until the process it started has stopped.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, OnceLock, PoisonError};
use std::thread;

use super::models::{AgyPermissionMode, agy_permission_mode, get_agy_model_selector};
use crate::cancel::CancelToken;
use crate::clock::Clock;
use crate::env::Platform;
use crate::executables::executable_resolver::build_spawn_spec;
use crate::external_sessions::types::ExternalSessionSource;
use crate::host::Host;
use crate::latch::Latch;
use crate::models::model_selection::resolve_catalog_model;
use crate::models::reasoning_control::KnownReasoning;
use crate::process::command_runner::{
    CommandResult, CommandSpec, CommandStatus, CommandStreamHandlers, RunningCommand, run_command,
};
use crate::provider_launcher::types::ProviderId;
use crate::provider_runtime::antigravity_stream::AntigravityStreamParser;
use crate::provider_runtime::execution::{ExecutionClock, ExecutionRunner, ProviderExecution};
use crate::provider_runtime::failures::pattern::JsRegex;
use crate::provider_runtime::failures::{
    ProviderFailure, ProviderFailureKind, classify_provider_failure, is_unknown_cli_option,
};
use crate::provider_runtime::native_continuation::{
    completed_native_session, is_missing_native_session, native_continuation,
};
use crate::provider_runtime::types::{
    ProviderChatRequest, ProviderModel, ReasoningControl, ReasoningTransport,
};
use crate::providers::run_control::RunControl;
use crate::providers::types::{
    BackendProgressUpdate, ProviderEvent, RunHandlers, SharedRunHandlers,
};
use crate::session::conversation::format_conversation_history;
use crate::session::types::RunProgressSource;

/// The message of an attempt that ended without a result or an error message.
const EXECUTION_FAILED: &str = "Google Antigravity CLI execution failed.";

/// Standard error that reports a tool refused under `agy`'s own permission policy.
static PERMISSION_BLOCK: LazyLock<JsRegex> =
    LazyLock::new(|| JsRegex::new("permission|soft.denied|requires approval", true));

/// One started `agy` process, as a run watches it.
pub trait AgyProcess: Send + Sync + 'static {
    /// Blocks until the process's result is known; an error when the attempt failed without
    /// one.
    fn wait(&self) -> Result<CommandResult, String>;
    /// Set once the process tree has stopped; `None` when the launcher does not report it,
    /// in which case the result stands for it.
    fn stopped(&self) -> Option<Latch>;
    /// Stops the process. Does nothing once it has closed.
    fn cancel(&self);
}

impl AgyProcess for RunningCommand {
    fn wait(&self) -> Result<CommandResult, String> {
        Ok(RunningCommand::wait(self))
    }

    fn stopped(&self) -> Option<Latch> {
        Some(RunningCommand::stopped(self))
    }

    fn cancel(&self) {
        RunningCommand::cancel(self);
    }
}

/// Starts one `agy` attempt with the given spec, delivering its output to the handlers. An
/// error means nothing was started.
pub type AgyLauncher = Arc<
    dyn Fn(CommandSpec, CommandStreamHandlers) -> Result<Box<dyn AgyProcess>, String> + Send + Sync,
>;

/// The launcher that starts real processes on `host`.
pub fn agy_process_launcher(host: Host) -> AgyLauncher {
    Arc::new(move |spec, streams| {
        let process = run_command(spec, streams, &host)?;
        Ok(Box::new(process) as Box<dyn AgyProcess>)
    })
}

/// What a run needs besides the request: how to start `agy`, which executable and platform
/// rules to use, and the models whose selectors it may run.
#[derive(Clone)]
pub struct AgyRunOptions {
    /// Starts each `agy` attempt.
    pub launcher: AgyLauncher,
    /// The resolved `agy` executable.
    pub executable: String,
    /// The platform whose launch rules apply (a Windows `.cmd` goes through `cmd.exe`).
    pub platform: Platform,
    /// The models to find the request's selector in; a request's own model descriptor
    /// replaces them.
    pub models: Vec<ProviderModel>,
    /// The environment the child inherits and the folder relative paths start from.
    pub host: Host,
    /// The clock tool activity is stamped with.
    pub clock: Arc<dyn Clock>,
    /// The clock of the task deadline and the quiet-provider notice; real time when absent.
    pub timers: Option<Arc<dyn ExecutionClock>>,
}

/// One attempt as [`ProviderExecution::run`] watches it, keeping the result for the run.
struct Attempt {
    process: Box<dyn AgyProcess>,
    result: OnceLock<Result<CommandResult, String>>,
    /// Set once the result is known and reported as a diagnostic.
    resolved: Latch,
}

impl ExecutionRunner for Attempt {
    fn wait_result(&self) -> bool {
        let result = self.process.wait();
        let reported = result.is_ok();
        let _ = self.result.set(result);
        reported
    }

    fn wait_stopped(&self) {
        // The result has been reported by now; the run may act on it.
        self.resolved.set();
        if let Some(stopped) = self.process.stopped() {
            stopped.wait();
        }
    }
}

#[derive(Default)]
struct RunState {
    canceled: bool,
    finished: bool,
    /// A saved conversation turned out to be missing; later attempts start fresh.
    resume_refused: bool,
    /// The CLI rejected `--mode`; later attempts leave it out.
    mode_refused: bool,
    /// An attempt is being started and its process is not known yet.
    launching: bool,
    /// The current attempt's process.
    child: Option<Arc<Attempt>>,
    /// The current attempt was asked to stop before its process was known.
    cancel_pending: bool,
}

/// A run in progress. Shared by the caller's cancel token, the output callbacks and the
/// thread that handles each attempt's result.
struct AgyRun {
    request: ProviderChatRequest,
    handlers: SharedRunHandlers,
    options: AgyRunOptions,
    selector: String,
    effort: Vec<String>,
    permission_mode: AgyPermissionMode,
    control: RunControl,
    execution: ProviderExecution,
    state: Mutex<RunState>,
}

fn progress(handlers: &dyn RunHandlers, id: &str, source: RunProgressSource, text: String) {
    handlers.event(ProviderEvent::Progress(BackendProgressUpdate {
        id: id.to_string(),
        source,
        text,
    }));
}

fn report_error(
    handlers: &dyn RunHandlers,
    message: String,
    raw_output: Option<String>,
    failure: Option<ProviderFailure>,
) {
    handlers.event(ProviderEvent::Error {
        message,
        raw_output,
        failure: failure.map(Box::new),
    });
}

impl AgyRun {
    fn lock(&self) -> MutexGuard<'_, RunState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn done(&self) -> bool {
        let state = self.lock();
        state.canceled || state.finished
    }

    fn finish(&self) {
        self.lock().finished = true;
        self.execution.finish();
        self.control.finish();
    }

    /// Finishes the run unless it already finished or was cancelled; true when this call
    /// finished it, so the caller reports the outcome.
    fn claim_finish(&self) -> bool {
        {
            let mut state = self.lock();
            if state.canceled || state.finished {
                return false;
            }
            state.finished = true;
        }
        self.execution.finish();
        self.control.finish();
        true
    }

    /// Stops the current attempt's process, or the next one to be known.
    fn cancel_child(&self) {
        let child = {
            let mut state = self.lock();
            if state.child.is_none() {
                state.cancel_pending = true;
            }
            state.child.clone()
        };
        if let Some(child) = child {
            child.process.cancel();
        }
    }

    /// The caller's cancellation: the run is over at once, and stops once its process has.
    fn cancel(&self) {
        let (child, launching) = {
            let mut state = self.lock();
            if state.finished || state.canceled {
                return;
            }
            state.canceled = true;
            (state.child.clone(), state.launching)
        };
        if let Some(child) = child {
            child.process.cancel();
        }
        // An attempt being started finishes the run once its process is tracked.
        if !launching {
            self.finish();
        }
    }

    fn prompt(&self, resumed: bool) -> String {
        match &self.request.conversation_history {
            Some(history) if !resumed && !history.is_empty() => format!(
                "Previous conversation:\n{}\n\nCurrent request:\n{}",
                format_conversation_history(history),
                self.request.prompt
            ),
            _ => self.request.prompt.clone(),
        }
    }

    /// Starts one attempt. An error means its command line could not be built; any other
    /// failure is reported to the handlers.
    fn run_attempt(self: &Arc<Self>) -> Result<(), String> {
        let (resume, mode_flag) = {
            let state = self.lock();
            if state.canceled || state.finished {
                return Ok(());
            }
            (!state.resume_refused, !state.mode_refused)
        };
        let reference = if resume {
            native_continuation(&self.request, ExternalSessionSource::Antigravity)
        } else {
            None
        };
        let mut args = vec!["--model".to_string(), self.selector.clone()];
        args.extend(self.effort.iter().cloned());
        if mode_flag {
            args.push("--mode".to_string());
            args.push(self.permission_mode.id().to_string());
        }
        args.extend(["--output-format", "stream-json", "--print-timeout", "0"].map(str::to_string));
        if let Some(reference) = &reference {
            args.push("--conversation".to_string());
            args.push(reference.session_id.clone());
        }
        // A prompt that starts with a dash would read as an option, so it travels attached to
        // the flag.
        let prompt = self.prompt(reference.is_some());
        if prompt.starts_with('-') {
            args.push(format!("--print={prompt}"));
        } else {
            args.push("-p".to_string());
            args.push(prompt);
        }
        let spawn = build_spawn_spec(
            &self.options.executable,
            &args,
            self.options.platform,
            &self.options.host,
        )?;

        let parser = Arc::new(Mutex::new(AntigravityStreamParser::new(
            self.execution.handlers(),
            Arc::clone(&self.options.clock),
        )));
        let received = Arc::new(AtomicBool::new(false));
        let streams = CommandStreamHandlers {
            on_stdout: Some(Box::new({
                let run = Arc::clone(self);
                let parser = Arc::clone(&parser);
                let received = Arc::clone(&received);
                move |chunk: &str| {
                    if run.done() {
                        return;
                    }
                    received.store(true, Ordering::SeqCst);
                    let failed = {
                        let mut parser = parser.lock().unwrap_or_else(PoisonError::into_inner);
                        parser.push(chunk);
                        parser.error().is_some()
                    };
                    if failed {
                        run.cancel_child();
                    }
                }
            })),
            on_stderr: Some(Box::new({
                let run = Arc::clone(self);
                move |chunk: &str| {
                    if PERMISSION_BLOCK.is_match(chunk) {
                        let mode = if run.lock().mode_refused {
                            "default"
                        } else {
                            run.permission_mode.id()
                        };
                        progress(
                            run.handlers.as_ref(),
                            "agy-permission",
                            RunProgressSource::Stderr,
                            format!(
                                "Antigravity blocked a tool under its native permission policy (mode {mode}); it cannot ask for approval in Ubume. Configure a scoped native permission rule if needed."
                            ),
                        );
                    }
                }
            })),
            on_process_lifecycle: None,
        };
        let spec = CommandSpec {
            executable: spawn.executable,
            args: spawn.args,
            cwd: self.request.workspace_root.clone(),
            env: Some(self.options.host.env.clone()),
            ..CommandSpec::default()
        };

        {
            let mut state = self.lock();
            state.launching = true;
            state.child = None;
            state.cancel_pending = false;
        }
        let launcher = Arc::clone(&self.options.launcher);
        let launched = self.execution.run(spec, streams, move |spec, streams| {
            launcher(spec, streams).map(|process| Attempt {
                process,
                result: OnceLock::new(),
                resolved: Latch::new(),
            })
        });
        let attempt = match launched {
            Ok(attempt) => attempt,
            Err(message) => {
                let canceled = {
                    let mut state = self.lock();
                    state.launching = false;
                    state.canceled
                };
                self.finish();
                if !canceled {
                    report_error(self.handlers.as_ref(), message, None, None);
                }
                return Ok(());
            }
        };
        let (canceled, stop) = {
            let mut state = self.lock();
            state.launching = false;
            state.child = Some(Arc::clone(&attempt));
            let pending = std::mem::take(&mut state.cancel_pending);
            (state.canceled, pending || state.canceled)
        };
        self.control.track(
            attempt
                .process
                .stopped()
                .unwrap_or_else(|| attempt.resolved.clone()),
        );
        if stop {
            attempt.process.cancel();
        }
        if canceled {
            self.finish();
            return Ok(());
        }

        let run = Arc::clone(self);
        let resumed = reference.is_some();
        thread::spawn(move || run.settle(&attempt, &parser, &received, resumed, mode_flag));
        Ok(())
    }

    /// Waits for an attempt's result and acts on it.
    fn settle(
        self: &Arc<Self>,
        attempt: &Attempt,
        parser: &Mutex<AntigravityStreamParser>,
        received: &AtomicBool,
        resumed: bool,
        mode_flag: bool,
    ) {
        attempt.resolved.wait();
        let outcome = match attempt.result.get() {
            Some(Ok(result)) => self.handle(attempt, result, parser, received, resumed, mode_flag),
            Some(Err(message)) => Err(message.clone()),
            None => Err(EXECUTION_FAILED.to_string()),
        };
        if let Err(message) = outcome
            && self.claim_finish()
        {
            report_error(self.handlers.as_ref(), message, None, None);
        }
    }

    fn handle(
        self: &Arc<Self>,
        attempt: &Attempt,
        result: &CommandResult,
        parser: &Mutex<AntigravityStreamParser>,
        received: &AtomicBool,
        resumed: bool,
        mode_flag: bool,
    ) -> Result<(), String> {
        if self.done() {
            return Ok(());
        }
        let mut parser = parser.lock().unwrap_or_else(PoisonError::into_inner);
        if !received.load(Ordering::SeqCst) {
            parser.push(&result.stdout);
        }
        parser.flush();
        if let Some(error) = parser.error()
            && result.status != CommandStatus::Timeout
        {
            if self.claim_finish() {
                report_error(
                    self.handlers.as_ref(),
                    error.to_string(),
                    Some(result.stderr.clone()),
                    Some(ProviderFailure {
                        kind: ProviderFailureKind::Protocol,
                        message: error.to_string(),
                        retryable: false,
                        retry_after_ms: None,
                        elapsed_ms: None,
                        timeout_phase: None,
                    }),
                );
            }
            return Ok(());
        }
        if result.status == CommandStatus::Canceled {
            self.claim_finish();
            return Ok(());
        }
        if resumed
            && !parser.productive()
            && is_missing_native_session(result.status, &result.stderr, parser.failure().as_deref())
        {
            drop(parser);
            self.lock().resume_refused = true;
            progress(
                self.handlers.as_ref(),
                "agy-session-recovery",
                RunProgressSource::Stderr,
                "Saved AGY conversation is unavailable; recovering this chat into a fresh conversation."
                    .to_string(),
            );
            return self.retry(attempt);
        }
        if mode_flag
            && !parser.productive()
            && result.status == CommandStatus::Failed
            && is_unknown_cli_option(&result.stderr, "--mode")
        {
            if self.permission_mode == AgyPermissionMode::Plan {
                // Retrying without `--mode` would drop the read-only promise: fail closed.
                drop(parser);
                let message = "Installed Antigravity CLI does not support --mode, so Ubume cannot enforce read-only/plan permissions.";
                if self.claim_finish() {
                    report_error(
                        self.handlers.as_ref(),
                        message.to_string(),
                        Some(result.stderr.clone()),
                        Some(classify_provider_failure(message, None)),
                    );
                }
                return Ok(());
            }
            drop(parser);
            self.lock().mode_refused = true;
            progress(
                self.handlers.as_ref(),
                "agy-mode-retry",
                RunProgressSource::Stderr,
                "This Antigravity CLI does not support --mode; retrying under its default permission policy."
                    .to_string(),
            );
            return self.retry(attempt);
        }
        let failure = self.execution.failure(result);
        let parser_failure = parser.failure();
        if result.status != CommandStatus::Completed
            || result.exit_code != Some(0)
            || parser_failure.is_some()
        {
            let message = failure
                .as_ref()
                .map(|failure| failure.message.clone())
                .or(parser_failure)
                .unwrap_or_else(|| result.user_message.clone());
            if self.claim_finish() {
                let failure = failure.unwrap_or_else(|| classify_provider_failure(&message, None));
                report_error(
                    self.handlers.as_ref(),
                    message,
                    Some(result.stderr.clone()),
                    Some(failure),
                );
            }
            return Ok(());
        }
        let text = parser.final_text();
        let session = parser.session_id().map(str::to_string);
        drop(parser);
        if self.done() {
            return Ok(());
        }
        if let Some(session_id) = session {
            self.handlers
                .event(ProviderEvent::NativeSession(completed_native_session(
                    &self.request,
                    ExternalSessionSource::Antigravity,
                    &session_id,
                    &text,
                )));
        }
        if self.claim_finish() {
            self.handlers
                .event(ProviderEvent::FinalAnswerObserved(text.clone()));
            self.handlers.event(ProviderEvent::Response(text));
        }
        Ok(())
    }

    /// Starts the next attempt once the last one's process has stopped.
    fn retry(self: &Arc<Self>, attempt: &Attempt) -> Result<(), String> {
        if let Some(stopped) = attempt.process.stopped() {
            stopped.wait();
        }
        if self.lock().canceled {
            return Ok(());
        }
        self.run_attempt()
    }
}

/// Runs a request on `agy` with the exact selector the model list advertises, adapting its
/// streamed output into run events. Errors that need no process (image attachments, no
/// verified selector) are reported to the handlers at once.
///
/// The returned token cancels the run: the run ends at once and its run control reports it
/// stopped once the process it started has. An error means the first command line could not
/// be built; nothing was started then, and the run control is never reported stopped.
pub fn run_antigravity_with_runner(
    request: ProviderChatRequest,
    handlers: SharedRunHandlers,
    options: AgyRunOptions,
) -> Result<CancelToken, String> {
    let token = CancelToken::new();
    if request
        .image_attachments
        .as_ref()
        .is_some_and(|images| !images.is_empty())
    {
        report_error(
            handlers.as_ref(),
            "Google's restored Antigravity adapter does not support image attachments.".to_string(),
            None,
            None,
        );
        return Ok(token);
    }
    let models = match &request.model_descriptor {
        Some(descriptor) => vec![descriptor.clone()],
        None => options.models.clone(),
    };
    let route = &request.route;
    let reasoning = route
        .reasoning
        .as_deref()
        .filter(|reasoning| !reasoning.is_empty());
    let select = |level: Option<&str>| {
        get_agy_model_selector(&route.model_id, level, &models)
            .filter(|selector| !selector.is_empty())
    };
    let selected = resolve_catalog_model(&models, &route.model_id);
    // A level the model does not take falls away instead of ending the run.
    let nearest;
    let (level, selector) = match select(reasoning) {
        Some(selector) => (reasoning, Some(selector)),
        None => {
            nearest = KnownReasoning::from(selected)
                .settle(ProviderId::Google, reasoning.unwrap_or_default());
            match select(Some(&nearest)) {
                Some(selector) if !nearest.is_empty() => (Some(nearest.as_str()), Some(selector)),
                _ => (None, select(None)),
            }
        }
    };
    let Some(selector) = selector else {
        let suffix = reasoning.map_or_else(String::new, |reasoning| format!(" / {reasoning}"));
        report_error(
            handlers.as_ref(),
            format!(
                "Antigravity has no verified selector for {}{suffix}. Refresh models and try again.",
                route.model_id
            ),
            None,
            None,
        );
        return Ok(token);
    };
    let effort = match (
        selected.and_then(|model| model.reasoning_control.as_ref()),
        level,
    ) {
        (
            Some(ReasoningControl::Levels {
                levels,
                transport: ReasoningTransport::Parameter,
                ..
            }),
            Some(reasoning),
        ) if levels.iter().any(|level| level.id == reasoning) => {
            vec!["--effort".to_string(), reasoning.to_string()]
        }
        _ => Vec::new(),
    };
    if let Some(notice) = KnownReasoning::from(selected).moved_notice(
        &route.model_id,
        reasoning.unwrap_or_default(),
        level.unwrap_or_default(),
    ) {
        progress(
            handlers.as_ref(),
            "reasoning-level",
            RunProgressSource::Stderr,
            notice,
        );
    }
    progress(
        handlers.as_ref(),
        "google-model",
        RunProgressSource::Stdout,
        format!("Using Google / {selector}"),
    );
    let control = RunControl::new(handlers.as_ref());
    let execution = match &options.timers {
        Some(timers) => ProviderExecution::with_clock(
            &request,
            Arc::clone(&handlers),
            &options.host,
            Arc::clone(timers),
        ),
        None => ProviderExecution::new(&request, Arc::clone(&handlers), &options.host),
    };
    let permission_mode = agy_permission_mode(&request);
    progress(
        handlers.as_ref(),
        "agy-permissions",
        RunProgressSource::Stdout,
        format!(
            "Antigravity permissions: {}. Antigravity cannot send approval prompts to Ubume; actions its policy would ask about are denied.",
            permission_mode.id()
        ),
    );
    let run = Arc::new(AgyRun {
        request,
        handlers,
        options,
        selector,
        effort,
        permission_mode,
        control,
        execution,
        state: Mutex::new(RunState::default()),
    });
    run.run_attempt()?;
    token.on_cancel(move || run.cancel());
    Ok(token)
}
