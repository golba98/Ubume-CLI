//! Running a prompt on Vibe: headless `vibe -p` for plan and read-only turns and whenever no
//! person can answer approvals, `vibe-acp` for interactive turns. The routed model and its
//! reasoning setting reach Vibe through the child's environment; the user's configuration is
//! never written.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;

use indexmap::IndexMap;
use ubume_json::{Object, Tri, Value, json};
use ubume_text::js;

use super::super::execution::{
    ExecutionClock, ExecutionRunner, ProviderExecution, SystemTimers, TimerId,
};
use super::super::failures::{ProviderFailure, ProviderFailureKind, is_unknown_cli_option};
use super::super::mistral_discovery::{is_safe_api_key_env_name, resolve_mistral_connection};
use super::super::native_continuation::{
    completed_native_session, is_missing_native_session, native_continuation,
};
use super::super::types::{ApprovalSurface, MistralExecutionClass, ProviderChatRequest, RunIntent};
use super::super::vibe_acp::{
    VibeAcpMode, VibeAcpTurn, VibeAcpTurnOptions, VibeAcpTurnResult, VibePlanStep,
    resolve_vibe_acp_executable,
};
use super::models::{VIBE_DEFAULT_MODEL_LABEL, VibeEffectiveModels, discover_mistral_vibe_models};
use super::runtime::{MISTRAL_VIBE_AUTH_MESSAGE, MISTRAL_VIBE_MISSING_MESSAGE};
use super::sessions::{FindVibeSessionOptions, find_latest_vibe_session};
use super::stream::{VibeStreamOptions, VibeStreamParser};
use crate::cancel::CancelToken;
use crate::clock::{Clock, SystemClock};
use crate::config::settings::Mode;
use crate::config::trust_store::is_project_trusted;
use crate::env::Env;
use crate::executables::executable_resolver::{VibeResolveOptions, resolve_vibe_executable};
use crate::external_sessions::types::ExternalSessionSource;
use crate::host::Host;
use crate::latch::Latch;
use crate::models::codex_model_capabilities::ReasoningEffortCapability;
use crate::models::model_selection::resolve_catalog_model;
use crate::models::reasoning_control::KnownReasoning;
use crate::process::command_runner::{
    CommandResult, CommandSpec, CommandStatus, CommandStreamHandlers, RunningCommand, StdinHandle,
    run_command,
};
use crate::process::process_validation::RealFiles;
use crate::provider_launcher::types::ProviderId;
use crate::providers::run_control::RunControl;
use crate::providers::types::{BackendProgressUpdate, ProviderEvent, SharedRunHandlers};
use crate::session::conversation::format_conversation_history;
use crate::session::types::RunProgressSource;
use crate::time::Zone;

/// How long a finished `vibe-acp` may linger after its input closes before it is stopped.
const VIBE_ACP_EXIT_GRACE_MS: f64 = 5_000.0;

/// The tools a plan or read-only turn keeps. Headless `--enabled-tools` disables every other
/// tool, so these turns cannot write files or run commands whatever Vibe's own permissions
/// say.
pub const VIBE_READ_ONLY_TOOLS: [&str; 3] = ["read_file", "grep", "todo"];

/// Appended to plan turns so Vibe's todo tracker holds the plan's steps.
pub const VIBE_PLAN_TODO_INSTRUCTION: &str = "Before your final message, record the plan's Steps as ordered entries with your todo tool (all pending). Only read_file, grep and todo are available in this turn; do not try to modify files or run commands.";

/// Shown when the installed Vibe cannot be restricted for a read-only turn.
pub const VIBE_READ_ONLY_UNSUPPORTED_MESSAGE: &str = "This Mistral Vibe CLI does not support the read-only options Ubume needs for planning and Read-only mode (--agent, --enabled-tools). Update Mistral Vibe; Ubume will not run this turn with write access.";

crate::string_enum! {
    /// The built-in Vibe agents a turn runs as; `auto-approve` is never used.
    pub enum VibeAgent {
        Ask = "ask",
        AcceptEdits = "accept-edits",
        SmartApprove = "smart-approve",
    }
}

/// Whether stderr reports missing or rejected credentials.
pub fn is_vibe_auth_failure(stderr: &str) -> bool {
    let lower = stderr.to_ascii_lowercase();
    ["api key", "401", "unauthorized", "authentication"]
        .iter()
        .any(|needle| lower.contains(needle))
}

/// Plan and read-only turns run Vibe read-only; Vibe 3 has no plan agent of its own.
pub fn is_vibe_read_only_turn(request: &ProviderChatRequest) -> bool {
    request.run_intent == Some(RunIntent::Plan) || request.runtime.mode == Mode::Suggest
}

/// The Vibe agent for a turn: `ask` (limited to [`VIBE_READ_ONLY_TOOLS`]) when read-only,
/// `smart-approve` with full access, `accept-edits` otherwise. Over `vibe-acp` the agent's
/// questions reach Ubume; headless, the agent alone decides what runs.
pub fn vibe_agent_for(request: &ProviderChatRequest) -> VibeAgent {
    if is_vibe_read_only_turn(request) {
        VibeAgent::Ask
    } else if request.runtime.mode == Mode::FullAuto {
        VibeAgent::SmartApprove
    } else {
        VibeAgent::AcceptEdits
    }
}

/// The `--agent` arguments for a turn; `legacy_plan` selects the read-only `plan` agent of
/// Vibe before 3.
pub fn build_vibe_agent_args(request: &ProviderChatRequest, legacy_plan: bool) -> Vec<String> {
    if legacy_plan {
        return vec!["--agent".to_string(), "plan".to_string()];
    }
    let mut args = vec![
        "--agent".to_string(),
        vibe_agent_for(request).id().to_string(),
    ];
    if is_vibe_read_only_turn(request) {
        for tool in VIBE_READ_ONLY_TOOLS {
            args.push("--enabled-tools".to_string());
            args.push(tool.to_string());
        }
    }
    args
}

/// Puts Vibe's todo steps ahead of its prose, so the plan under review is Vibe's own step
/// list.
pub fn compose_vibe_plan(steps: &[VibePlanStep], prose: &str) -> String {
    if steps.is_empty() {
        return prose.to_string();
    }
    let list = steps
        .iter()
        .enumerate()
        .map(|(index, step)| {
            let mark = if step.status == "completed" {
                "[x]"
            } else {
                "[ ]"
            };
            format!("{}. {mark} {}", index + 1, step.content)
        })
        .collect::<Vec<_>>()
        .join("\n");
    let body = js::trim(prose);
    let tail = if body.is_empty() {
        String::new()
    } else {
        format!("\n\n{body}")
    };
    format!("## Todo steps (Vibe)\n\n{list}{tail}")
}

fn is_missing_vibe_agent(stderr: &str, agent: &str) -> bool {
    stderr.contains(&format!("Agent '{agent}' not found"))
}

fn text_field<'a>(record: Option<&'a Object>, key: &str) -> Option<&'a str> {
    record
        .and_then(|record| record.get(key))
        .and_then(Value::as_str)
}

fn entry_levels(ids: &[Value]) -> Vec<ReasoningEffortCapability> {
    ids.iter()
        .filter_map(Value::as_str)
        .map(|id| ReasoningEffortCapability {
            id: id.to_string(),
            label: id.to_string(),
            description: None,
        })
        .collect()
}

/// The child environment that selects the routed model and reasoning without touching the
/// user's Vibe configuration; shared by the headless and protocol launches. `env` is the
/// environment to start from; `host` locates the configuration.
pub fn build_vibe_spawn_env(
    request: &ProviderChatRequest,
    env: &Env,
    host: &Host,
    effective: Option<&VibeEffectiveModels>,
) -> Result<Env, String> {
    vibe_spawn(request, env, host, effective).map(|(env, _)| env)
}

/// [`build_vibe_spawn_env`], and what to tell the user when Vibe gets another reasoning level
/// than was picked.
fn vibe_spawn(
    request: &ProviderChatRequest,
    env: &Env,
    host: &Host,
    effective: Option<&VibeEffectiveModels>,
) -> Result<(Env, Option<String>), String> {
    let workspace_root = &request.workspace_root;
    let model_id = js::trim(&request.route.model_id);
    let mut spawn_env = env.clone();
    if model_id.is_empty() || model_id == VIBE_DEFAULT_MODEL_LABEL {
        return Ok((spawn_env, None));
    }
    let lookup_host = Host {
        env: env.clone(),
        ..host.clone()
    };
    let discovered = match &request.model_descriptor {
        Some(descriptor) => Some(descriptor.clone()),
        None => {
            let discovery = discover_mistral_vibe_models(workspace_root, &lookup_host, effective);
            resolve_catalog_model(&discovery.models, model_id).cloned()
        }
    };
    let Some(discovered) = discovered.filter(|model| {
        resolve_catalog_model(std::slice::from_ref(model), model_id).is_some()
            && model.available != Tri::Value(false)
            && model.mistral_execution_class != Some(MistralExecutionClass::Unsupported)
    }) else {
        return Err(format!(
            "The selected Mistral Vibe model {model_id} is not present in the current Vibe configuration or authenticated Mistral chat catalogue. Refresh models and select a supported model."
        ));
    };
    let levels = discovered
        .supported_reasoning_levels
        .as_deref()
        .unwrap_or_default();
    let connection = resolve_mistral_connection(
        workspace_root,
        request.provider_config.as_ref(),
        &lookup_host,
    );
    let raw = match &discovered.raw {
        Tri::Value(Value::Object(raw)) => Some(raw),
        _ => None,
    };
    let configured = match raw.and_then(|raw| raw.get("vibeConfig")) {
        Some(Value::Object(config)) => Some(config),
        _ => raw.filter(|raw| {
            raw.get("alias").is_some_and(Value::is_string)
                && raw.get("name").is_some_and(Value::is_string)
        }),
    };
    // A configured alias resolves to its configured request name; an API id sharing that
    // row is still sent as the exact selected id.
    let vibe_config =
        configured.filter(|config| text_field(Some(config), "alias") == Some(model_id));
    let model_name = text_field(vibe_config, "name")
        .unwrap_or(model_id)
        .to_string();
    let model_provider = text_field(vibe_config, "provider")
        .filter(|provider| !provider.is_empty())
        .unwrap_or("mistral")
        .to_string();
    let configured_model = connection.configured_models.iter().find_map(|item| {
        item.as_object()
            .filter(|item| item.get("alias").and_then(Value::as_str) == Some(model_id))
    });
    let configured_levels = vibe_config
        .and_then(|config| config.get("thinkingLevels"))
        .filter(|levels| levels.is_array());
    // A level the model does not take never ends the run. The entry's own levels are what
    // Vibe gets, so they decide; a saved model list may name them nowhere else.
    let own_levels = match configured_levels {
        Some(Value::Array(ids)) => Some(crate::provider_runtime::types::ProviderModel {
            reasoning_control: None,
            supported_reasoning_levels: Some(entry_levels(ids)),
            ..discovered.clone()
        }),
        _ => None,
    };
    let known = KnownReasoning::from(Some(own_levels.as_ref().unwrap_or(&discovered)));
    let picked = request.route.reasoning.as_deref().unwrap_or_default();
    let used = if picked.is_empty() {
        String::new()
    } else {
        known.settle(ProviderId::Mistral, picked)
    };
    let notice = known.moved_notice(model_id, picked, &used);
    let selected = Some(used).filter(|level| !level.is_empty());
    let inherited_thinking =
        text_field(vibe_config, "thinking").or_else(|| text_field(configured_model, "thinking"));
    // Nothing picked leaves Vibe's own setting. A model Vibe has no entry for and that is
    // listed without levels is declared as one that does not think.
    let declared_off = selected.is_none()
        && inherited_thinking.is_none()
        && vibe_config.is_none()
        && levels.is_empty();
    // The API's two levels, under the names Vibe has for them. Vibe resets a setting that is
    // not in the list sent with it, so the list goes only with a level picked from them.
    let api_levels =
        selected.is_some() && levels.iter().map(|level| &level.id).eq(["none", "high"]);
    let thinking = match selected {
        // For the API's levels, `none` is what Vibe calls `low`.
        Some(level) if configured_levels.is_none() && level == "none" => Some("low".to_string()),
        Some(level) => Some(level),
        None => inherited_thinking
            .or(declared_off.then_some("off"))
            .map(str::to_string),
    };

    // A key set to `None` is left out, as `JSON.stringify` leaves out `undefined`, but keeps
    // its place if the configuration had it.
    let mut entry: IndexMap<String, Option<Value>> = IndexMap::new();
    if let Some(Value::Object(configuration)) =
        vibe_config.and_then(|config| config.get("configuration"))
    {
        for (key, value) in configuration {
            entry.insert(key.clone(), Some(value.clone()));
        }
    }
    entry.insert("name".to_string(), Some(Value::String(model_name)));
    entry.insert(
        "alias".to_string(),
        Some(Value::String(model_id.to_string())),
    );
    entry.insert(
        "provider".to_string(),
        Some(Value::String(model_provider.clone())),
    );
    entry.insert("thinking".to_string(), thinking.clone().map(Value::String));
    let thinking_levels = match configured_levels {
        Some(levels) => Some(levels.clone()),
        None if api_levels => Some(json!(["low", "high"])),
        None => declared_off.then(|| json!(["off"])),
    };
    entry.insert("thinking_levels".to_string(), thinking_levels);
    let supports_images = match vibe_config.and_then(|config| config.get("supportsImages")) {
        Some(Value::Bool(flag)) => *flag,
        _ => discovered
            .capabilities
            .as_ref()
            .is_some_and(|capabilities| capabilities.vision == Some(true)),
    };
    entry.insert(
        "supports_images".to_string(),
        Some(Value::Bool(supports_images)),
    );
    let max_context_length = match vibe_config.and_then(|config| config.get("maxContextLength")) {
        Some(length @ Value::Number(_)) => Some(length.clone()),
        _ => match discovered.context_window {
            Tri::Value(window) => Some(json!(window)),
            _ => None,
        },
    };
    entry.insert("max_context_length".to_string(), max_context_length);
    let entry: Object = entry
        .into_iter()
        .filter_map(|(key, value)| value.map(|value| (key, value)))
        .collect();
    spawn_env.set(
        "VIBE_MODELS",
        &ubume_json::stringify(&Value::Array(vec![Value::Object(entry)])),
    );
    if model_provider == "mistral"
        && let Some(key) = connection.api_key.as_deref().filter(|key| !key.is_empty())
        && is_safe_api_key_env_name(&connection.api_key_env)
    {
        spawn_env.set(&connection.api_key_env, key);
    }
    if discovered
        .capabilities
        .as_ref()
        .is_some_and(|capabilities| capabilities.tools == Some(false))
    {
        spawn_env.set("VIBE_ENABLED_TOOLS", "[]");
    }
    let custom_base = request
        .provider_config
        .as_ref()
        .and_then(|config| config.base_url.as_deref())
        .is_some_and(|base| !base.is_empty());
    if model_provider == "mistral" && custom_base {
        spawn_env.set(
            "VIBE_PROVIDERS",
            &ubume_json::stringify(&json!([{
                "name": "mistral",
                "api_base": connection.base_url,
                "api_key_env_var": connection.api_key_env,
                "backend": "mistral",
            }])),
        );
    }
    spawn_env.set("VIBE_ACTIVE_MODEL", model_id);
    Ok((spawn_env, notice))
}

// ─── Running ─────────────────────────────────────────────────────────────────────────────

/// One started Vibe process as a run sees it.
pub trait VibeProcess: Send + Sync {
    /// Blocks until the process has exited and its output closed; may be called again.
    fn wait(&self) -> CommandResult;
    /// Set once the process tree has been torn down.
    fn stopped(&self) -> Latch;
    /// Stops the process tree.
    fn cancel(&self);
    /// The child's standard input when it was left open.
    fn stdin(&self) -> Option<StdinHandle>;
}

impl VibeProcess for RunningCommand {
    fn wait(&self) -> CommandResult {
        RunningCommand::wait(self)
    }

    fn stopped(&self) -> Latch {
        RunningCommand::stopped(self)
    }

    fn cancel(&self) {
        RunningCommand::cancel(self);
    }

    fn stdin(&self) -> Option<StdinHandle> {
        Some(RunningCommand::stdin(self))
    }
}

/// Starts a Vibe process; an error is a launch refused before anything started.
pub type VibeRunner = Arc<
    dyn Fn(CommandSpec, CommandStreamHandlers) -> Result<Box<dyn VibeProcess>, String>
        + Send
        + Sync,
>;
/// Resolves the `vibe` executable for a workspace.
pub type ResolveVibeFn = Arc<dyn Fn(&str) -> Result<Option<String>, String> + Send + Sync>;
/// Finds the native session a headless run created.
pub type FindVibeSessionFn =
    Arc<dyn Fn(&FindVibeSessionOptions, &Host) -> Option<String> + Send + Sync>;

/// What a run uses from its surroundings. [`MistralVibeDeps::new`] gives the real ones.
#[derive(Clone)]
pub struct MistralVibeDeps {
    /// The platform, environment, home and working folder; the environment is the one the
    /// child inherits.
    pub host: Host,
    /// Starts processes; [`run_command`] when absent.
    pub runner: Option<VibeRunner>,
    /// Finds `vibe`; [`resolve_vibe_executable`] when absent.
    pub resolve_executable: Option<ResolveVibeFn>,
    /// Finds the session a run created; [`find_latest_vibe_session`] when absent.
    pub find_session: Option<FindVibeSessionFn>,
    /// Wall-clock time for spawn times and tool activity.
    pub clock: Arc<dyn Clock>,
    /// Timers for the task deadline, the quiet notice and the protocol exit grace.
    pub timers: Arc<dyn ExecutionClock>,
    /// The zone a session start time without an offset is read in.
    pub zone: Zone,
    /// Model lists a live refresh stored.
    pub effective: Option<VibeEffectiveModels>,
}

impl MistralVibeDeps {
    /// The real surroundings of `host`.
    pub fn new(host: Host) -> MistralVibeDeps {
        MistralVibeDeps {
            host,
            runner: None,
            resolve_executable: None,
            find_session: None,
            clock: Arc::new(SystemClock),
            timers: Arc::new(SystemTimers::new()),
            zone: Zone::Local,
            effective: None,
        }
    }
}

/// An attempt as the execution watches it.
struct Attempt(Box<dyn VibeProcess>);

impl ExecutionRunner for Attempt {
    fn wait_result(&self) -> bool {
        self.0.wait();
        true
    }

    fn wait_stopped(&self) {
        self.0.stopped().wait();
    }
}

type Cancel = Arc<dyn Fn() + Send + Sync>;

#[derive(Default)]
struct RunState {
    cancelled: bool,
    finished: bool,
    /// Starting an attempt: a cancellation leaves finishing to the attempt, which must first
    /// register its process.
    spawning: bool,
    current_cancel: Option<Cancel>,
    /// The protocol turn of the current attempt, whose continuations a cancellation runs.
    current_turn: Option<VibeAcpTurn>,
    allow_agent_flag: bool,
    legacy_plan_agent: bool,
}

/// What a run does after an attempt.
enum Next {
    Done,
    Headless(Option<String>),
}

struct VibeRun {
    request: ProviderChatRequest,
    handlers: SharedRunHandlers,
    execution: ProviderExecution,
    control: RunControl,
    deps: MistralVibeDeps,
    runner: VibeRunner,
    agent: VibeAgent,
    read_only: bool,
    state: Mutex<RunState>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl VibeRun {
    fn state(&self) -> MutexGuard<'_, RunState> {
        lock(&self.state)
    }

    fn stopped_or_finished(&self) -> bool {
        let state = self.state();
        state.cancelled || state.finished
    }

    fn cancelled(&self) -> bool {
        self.state().cancelled
    }

    fn progress(&self, id: &str, source: RunProgressSource, text: String) {
        self.handlers
            .event(ProviderEvent::Progress(BackendProgressUpdate {
                id: id.to_string(),
                source,
                text,
            }));
    }

    fn error_event(
        message: String,
        raw_output: Option<String>,
        failure: Option<ProviderFailure>,
    ) -> ProviderEvent {
        ProviderEvent::Error {
            message,
            raw_output,
            failure: failure.map(Box::new),
        }
    }

    /// Ends the run: no more output is taken, `report` reports the outcome, continuations of a
    /// protocol turn run, and then the run counts as finished once its processes are gone.
    fn end(&self, turn: Option<&VibeAcpTurn>, report: impl FnOnce()) {
        self.state().finished = true;
        self.execution.finish();
        report();
        if let Some(turn) = turn {
            turn.run_microtasks();
        }
        self.control.finish();
    }

    fn finish(&self) {
        self.end(None, || {});
    }

    fn fail(
        &self,
        turn: Option<&VibeAcpTurn>,
        message: String,
        raw_output: Option<String>,
        failure: Option<ProviderFailure>,
    ) {
        self.end(turn, || {
            self.handlers
                .event(VibeRun::error_event(message, raw_output, failure));
        });
    }

    fn cancel(&self) {
        let (cancel, defer, turn) = {
            let mut state = self.state();
            if state.cancelled || state.finished {
                return;
            }
            state.cancelled = true;
            (
                state.current_cancel.clone(),
                state.spawning,
                state.current_turn.clone(),
            )
        };
        if let Some(cancel) = cancel {
            cancel();
        }
        if !defer {
            self.finish();
        }
        if let Some(turn) = turn {
            turn.run_microtasks();
        }
    }

    /// Marks an attempt as starting; false when the run already ended.
    fn begin_spawn(&self) -> bool {
        let mut state = self.state();
        if state.cancelled || state.finished {
            return false;
        }
        state.spawning = true;
        true
    }

    /// Registers a started attempt. A cancellation that came while it started stops it now.
    fn register(&self, attempt: &Arc<Attempt>, cancel: Cancel, turn: Option<VibeAcpTurn>) {
        self.control.track(attempt.0.stopped());
        let cancelled = {
            let mut state = self.state();
            state.spawning = false;
            state.current_turn = turn;
            if state.cancelled {
                true
            } else {
                state.current_cancel = Some(Arc::clone(&cancel));
                false
            }
        };
        if cancelled {
            cancel();
            self.finish();
        }
    }

    /// A launch refused before anything started.
    fn launch_refused(&self, error: String) {
        let ended = {
            let mut state = self.state();
            state.spawning = false;
            state.cancelled || state.finished
        };
        if ended {
            self.finish();
        } else {
            self.fail(None, error, None, None);
        }
    }

    fn launch(
        &self,
        spec: CommandSpec,
        streams: CommandStreamHandlers,
    ) -> Result<Arc<Attempt>, String> {
        let runner = Arc::clone(&self.runner);
        self.execution.run(spec, streams, move |spec, streams| {
            runner(spec, streams).map(Attempt)
        })
    }

    fn history_prompt(&self, prompt: &str) -> String {
        match self.request.conversation_history.as_deref() {
            Some(history) if !history.is_empty() => format!(
                "Previous conversation:\n{}\n\nCurrent request:\n{prompt}",
                format_conversation_history(history)
            ),
            _ => prompt.to_string(),
        }
    }

    fn spawn_env(&self) -> Result<Env, String> {
        let (env, notice) = vibe_spawn(
            &self.request,
            &self.deps.host.env,
            &self.deps.host,
            self.deps.effective.as_ref(),
        )?;
        if let Some(notice) = notice {
            self.progress("reasoning-level", RunProgressSource::Stderr, notice);
        }
        Ok(env)
    }

    /// One headless `vibe -p` attempt, through its result.
    fn run_attempt(self: &Arc<Self>, executable: &str, resume_session_id: Option<String>) -> Next {
        if self.stopped_or_finished() {
            return Next::Done;
        }
        let (used_agent_flag, legacy_plan_agent) = {
            let state = self.state();
            (state.allow_agent_flag, state.legacy_plan_agent)
        };
        let request = &self.request;
        let text = if self.read_only {
            if legacy_plan_agent {
                "Starting Mistral Vibe CLI (legacy read-only agent plan).".to_string()
            } else {
                let planning = if request.run_intent == Some(RunIntent::Plan) {
                    " Planning is managed by Ubume; Vibe records the steps in its todo tracker."
                } else {
                    ""
                };
                format!(
                    "Starting Mistral Vibe CLI read-only (agent ask; tools {}).{planning}",
                    VIBE_READ_ONLY_TOOLS.join(", ")
                )
            }
        } else {
            format!(
                "Starting Mistral Vibe CLI (agent {}). Vibe cannot send approval prompts to Ubume; actions its agent would ask about are denied.",
                self.agent.id()
            )
        };
        self.progress("mistral-route", RunProgressSource::Stdout, text);
        let mut args: Vec<String> = ["-p", "--output", "streaming"]
            .iter()
            .map(|arg| arg.to_string())
            .collect();
        // Vibe is told to trust the folder only when the run can write and the user has
        // trusted that project.
        if !self.read_only && is_project_trusted(&self.deps.host, &request.workspace_root) {
            args.push("--trust".to_string());
        }
        args.push("--workdir".to_string());
        args.push(request.workspace_root.clone());
        if used_agent_flag {
            args.extend(build_vibe_agent_args(request, legacy_plan_agent));
        }
        if let Some(session) = resume_session_id.as_deref().filter(|id| !id.is_empty()) {
            args.push("--resume".to_string());
            args.push(session.to_string());
        }
        let spawn_env = match self.spawn_env() {
            Ok(env) => env,
            Err(error) => {
                self.fail(None, error, None, None);
                return Next::Done;
            }
        };
        let resuming = resume_session_id
            .as_deref()
            .is_some_and(|id| !id.is_empty());
        let turn_prompt = if request.run_intent == Some(RunIntent::Plan) {
            format!("{}\n\n{VIBE_PLAN_TODO_INSTRUCTION}", request.prompt)
        } else {
            request.prompt.clone()
        };
        let prompt = if resuming {
            turn_prompt.clone()
        } else {
            self.history_prompt(&turn_prompt)
        };
        let parser = Arc::new(Mutex::new(VibeStreamParser::new(
            self.execution.handlers(),
            VibeStreamOptions {
                start_after_user_prompt: resuming.then(|| turn_prompt.clone()),
            },
            Arc::clone(&self.deps.clock),
        )));
        let spawned_at = self.deps.clock.now_ms();
        let received = Arc::new(AtomicBool::new(false));
        let ready = Latch::new();

        let on_stdout = {
            let run = Arc::clone(self);
            let parser = Arc::clone(&parser);
            let received = Arc::clone(&received);
            let ready = ready.clone();
            move |chunk: &str| {
                ready.wait();
                if run.stopped_or_finished() {
                    return;
                }
                received.store(true, Ordering::SeqCst);
                let failed = {
                    let mut parser = lock(&parser);
                    parser.push(chunk);
                    parser.error().is_some()
                };
                if failed {
                    let cancel = run.state().current_cancel.clone();
                    if let Some(cancel) = cancel {
                        cancel();
                    }
                }
            }
        };
        if !self.begin_spawn() {
            return Next::Done;
        }
        let attempt = self.launch(
            CommandSpec {
                executable: executable.to_string(),
                args,
                cwd: request.workspace_root.clone(),
                env: Some(spawn_env),
                stdin_data: Some(prompt.clone()),
                ..CommandSpec::default()
            },
            CommandStreamHandlers {
                on_stdout: Some(Box::new(on_stdout)),
                on_stderr: None,
                on_process_lifecycle: None,
            },
        );
        let attempt = match attempt {
            Ok(attempt) => attempt,
            Err(error) => {
                ready.set();
                self.launch_refused(error);
                return Next::Done;
            }
        };
        let canceler = Arc::clone(&attempt);
        self.register(&attempt, Arc::new(move || canceler.0.cancel()), None);
        ready.set();

        let result = attempt.0.wait();
        if self.stopped_or_finished() {
            self.finish();
            return Next::Done;
        }
        let mut parser = lock(&parser);
        if !received.load(Ordering::SeqCst) {
            parser.push(&result.stdout);
        }
        parser.flush();
        if let Some(error) = parser.error()
            && result.status != CommandStatus::Timeout
        {
            self.fail(
                None,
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
            return Next::Done;
        }
        if result.status == CommandStatus::Canceled {
            self.finish();
            return Next::Done;
        }
        if result.status != CommandStatus::Completed || result.exit_code != Some(0) {
            return self.headless_failure(
                &attempt,
                &parser,
                &result,
                executable,
                resume_session_id,
                used_agent_flag,
            );
        }

        let prose = parser.final_text();
        if parser.assistant_text().is_empty() && !prose.is_empty() {
            self.handlers
                .event(ProviderEvent::AssistantDelta(prose.clone()));
        }
        let final_text = if request.run_intent == Some(RunIntent::Plan) {
            compose_vibe_plan(parser.plan_steps(), &prose)
        } else {
            prose.clone()
        };
        let session_id = match parser.session_id() {
            Some(id) => Some(id.to_string()),
            None => match resume_session_id {
                Some(id) => Some(id),
                None => {
                    let options = FindVibeSessionOptions {
                        workspace_root: request.workspace_root.clone(),
                        since_ms: spawned_at,
                        prompt: Some(prompt),
                        response: Some(prose),
                        zone: self.deps.zone,
                    };
                    match &self.deps.find_session {
                        Some(find) => find(&options, &self.deps.host),
                        None => find_latest_vibe_session(&options, &self.deps.host),
                    }
                }
            },
        };
        drop(parser);
        if self.cancelled() {
            self.finish();
            return Next::Done;
        }
        if let Some(session_id) = session_id.filter(|id| !id.is_empty()) {
            self.handlers
                .event(ProviderEvent::NativeSession(completed_native_session(
                    request,
                    ExternalSessionSource::Vibe,
                    &session_id,
                    &final_text,
                )));
        }
        self.end(None, || {
            self.handlers
                .event(ProviderEvent::FinalAnswerObserved(final_text.clone()));
            self.handlers.event(ProviderEvent::Response(final_text));
        });
        Next::Done
    }

    /// A headless attempt that failed: a retry the reference allows, or the error.
    fn headless_failure(
        self: &Arc<Self>,
        attempt: &Arc<Attempt>,
        parser: &VibeStreamParser,
        result: &CommandResult,
        executable: &str,
        resume_session_id: Option<String>,
        used_agent_flag: bool,
    ) -> Next {
        let stderr = &result.stderr;
        if is_vibe_auth_failure(stderr) {
            self.fail(
                None,
                MISTRAL_VIBE_AUTH_MESSAGE.to_string(),
                Some(stderr.clone()),
                None,
            );
            return Next::Done;
        }
        if result.status == CommandStatus::SpawnError
            && result.error_code.as_deref() == Some("ENOENT")
        {
            self.fail(None, MISTRAL_VIBE_MISSING_MESSAGE.to_string(), None, None);
            return Next::Done;
        }
        let legacy_plan_agent = self.state().legacy_plan_agent;
        let productive = parser.productive();
        let retry = |run: &Arc<Self>, resume: Option<String>| {
            attempt.0.stopped().wait();
            if run.cancelled() {
                Next::Done
            } else {
                let _ = executable;
                Next::Headless(resume)
            }
        };
        if self.read_only
            && !legacy_plan_agent
            && !productive
            && is_missing_vibe_agent(stderr, self.agent.id())
        {
            // Vibe before 3 has no `ask` agent but ships a read-only `plan` agent.
            self.state().legacy_plan_agent = true;
            self.progress(
                "vibe-agent-retry",
                RunProgressSource::Stderr,
                "This Vibe CLI has no ask agent; retrying with its read-only plan agent."
                    .to_string(),
            );
            return retry(self, resume_session_id);
        }
        let trimmed = js::trim(stderr);
        let raw_stderr = (!trimmed.is_empty()).then(|| trimmed.to_string());
        if self.read_only
            && !productive
            && (is_unknown_cli_option(stderr, "--agent")
                || is_unknown_cli_option(stderr, "--enabled-tools")
                || is_missing_vibe_agent(stderr, "plan"))
        {
            // A read-only turn never runs without its restriction.
            self.fail(
                None,
                VIBE_READ_ONLY_UNSUPPORTED_MESSAGE.to_string(),
                raw_stderr,
                None,
            );
            return Next::Done;
        }
        if used_agent_flag
            && !self.read_only
            && !productive
            && result.status == CommandStatus::Failed
            && is_unknown_cli_option(stderr, "--agent")
        {
            self.state().allow_agent_flag = false;
            self.progress(
                "vibe-agent-retry",
                RunProgressSource::Stderr,
                "This Vibe CLI does not support --agent; retrying with its configured default agent."
                    .to_string(),
            );
            return retry(self, resume_session_id);
        }
        let resuming = resume_session_id
            .as_deref()
            .is_some_and(|id| !id.is_empty());
        if resuming && !productive && is_missing_native_session(result.status, stderr, None) {
            self.progress(
                "vibe-resume-retry",
                RunProgressSource::Stderr,
                "Saved Vibe session could not be resumed; retrying with a fresh session."
                    .to_string(),
            );
            return retry(self, None);
        }
        let failure = self.execution.failure(result);
        let message = failure.as_ref().map_or_else(
            || result.user_message.clone(),
            |failure| failure.message.clone(),
        );
        self.fail(None, message, raw_stderr, failure);
        Next::Done
    }

    /// One `vibe-acp` attempt, through its result. A failure before the prompt was sent
    /// falls back to headless once; after that it never retries, so the agent cannot act
    /// twice.
    fn run_acp_attempt(
        self: &Arc<Self>,
        executable: &str,
        acp_executable: &str,
        mode: VibeAcpMode,
        resume_session_id: Option<String>,
    ) -> Next {
        if self.stopped_or_finished() {
            return Next::Done;
        }
        self.progress(
            "mistral-route",
            RunProgressSource::Stdout,
            format!(
                "Starting Mistral Vibe (agent {}) through vibe-acp. Actions Vibe asks about are approved in Ubume.",
                mode.id()
            ),
        );
        let spawn_env = match self.spawn_env() {
            Ok(env) => env,
            Err(error) => {
                self.fail(None, error, None, None);
                return Next::Done;
            }
        };
        let request = &self.request;
        let stdin: Arc<Mutex<Option<StdinHandle>>> = Arc::new(Mutex::new(None));
        let attempt_slot: Arc<Mutex<Option<Arc<Attempt>>>> = Arc::new(Mutex::new(None));
        let turn_result: Arc<Mutex<Option<VibeAcpTurnResult>>> = Arc::new(Mutex::new(None));
        let failure: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        let exit_timer: Arc<Mutex<Option<TimerId>>> = Arc::new(Mutex::new(None));
        let cancel_attempt = {
            let slot = Arc::clone(&attempt_slot);
            move || {
                let attempt = lock(&slot).clone();
                if let Some(attempt) = attempt {
                    attempt.0.cancel();
                }
            }
        };
        let execution = self.execution.clone();
        let turn = VibeAcpTurn::new(VibeAcpTurnOptions {
            workspace_root: request.workspace_root.clone(),
            mode,
            fresh_prompt: self.history_prompt(&request.prompt),
            resume_prompt: request.prompt.clone(),
            resume_session_id: resume_session_id.clone(),
            handlers: self.execution.handlers(),
            approvals: Some(Arc::clone(&self.handlers)),
            on_awaiting_user: Some(Box::new(move |waiting| execution.awaiting_user(waiting))),
            write: {
                let stdin = Arc::clone(&stdin);
                Arc::new(move |line: &str| {
                    let stdin = lock(&stdin);
                    match stdin.as_ref().filter(|stdin| stdin.is_open()) {
                        Some(stdin) => {
                            stdin.write(line);
                            true
                        }
                        None => false,
                    }
                })
            },
            on_turn_end: {
                let turn_result = Arc::clone(&turn_result);
                let stdin = Arc::clone(&stdin);
                let exit_timer = Arc::clone(&exit_timer);
                let timers = Arc::clone(&self.deps.timers);
                let cancel_attempt = cancel_attempt.clone();
                Box::new(move |result| {
                    *lock(&turn_result) = Some(result);
                    // Closing standard input ends the server; it is stopped if it lingers.
                    if let Some(stdin) = lock(&stdin).as_ref().filter(|stdin| stdin.is_open()) {
                        stdin.end();
                    }
                    let cancel_attempt = cancel_attempt.clone();
                    let timer = timers.set_timer(Box::new(cancel_attempt), VIBE_ACP_EXIT_GRACE_MS);
                    *lock(&exit_timer) = Some(timer);
                })
            },
            on_failure: {
                let failure = Arc::clone(&failure);
                let cancel_attempt = cancel_attempt.clone();
                Box::new(move |reported| {
                    *lock(&failure) = Some(reported.message);
                    cancel_attempt();
                })
            },
            clock: Arc::clone(&self.deps.clock),
            host: self.deps.host.clone(),
        });
        let ready = Latch::new();
        let on_stdout = {
            let run = Arc::clone(self);
            let turn = turn.clone();
            let ready = ready.clone();
            move |chunk: &str| {
                ready.wait();
                if !run.stopped_or_finished() {
                    turn.push(chunk);
                }
            }
        };
        if !self.begin_spawn() {
            return Next::Done;
        }
        let attempt = self.launch(
            CommandSpec {
                executable: acp_executable.to_string(),
                args: Vec::new(),
                cwd: request.workspace_root.clone(),
                env: Some(spawn_env),
                stdin_data: Some(turn.initial_line().to_string()),
                keep_stdin_open: true,
                ..CommandSpec::default()
            },
            CommandStreamHandlers {
                on_stdout: Some(Box::new(on_stdout)),
                on_stderr: None,
                on_process_lifecycle: None,
            },
        );
        let attempt = match attempt {
            Ok(attempt) => attempt,
            Err(error) => {
                ready.set();
                self.launch_refused(error);
                return Next::Done;
            }
        };
        *lock(&stdin) = attempt.0.stdin();
        *lock(&attempt_slot) = Some(Arc::clone(&attempt));
        let cancel_turn = {
            let turn = turn.clone();
            let attempt = Arc::clone(&attempt);
            Arc::new(move || {
                turn.cancel();
                turn.dispose();
                attempt.0.cancel();
            })
        };
        self.register(&attempt, cancel_turn, Some(turn.clone()));
        ready.set();

        let result = attempt.0.wait();
        if let Some(timer) = lock(&exit_timer).take() {
            self.deps.timers.clear_timer(timer);
        }
        turn.flush();
        turn.dispose();
        if self.stopped_or_finished() {
            self.end(Some(&turn), || {});
            return Next::Done;
        }
        let completed = lock(&turn_result).take();
        if let Some(completed) = completed {
            if completed.stop_reason == "cancelled" {
                self.fail(
                    Some(&turn),
                    "Mistral Vibe stopped the turn before finishing.".to_string(),
                    None,
                    None,
                );
                return Next::Done;
            }
            if completed.stop_reason == "max_tokens" || completed.stop_reason == "max_turn_requests"
            {
                self.progress(
                    "vibe-acp-stop",
                    RunProgressSource::Stderr,
                    format!(
                        "Mistral Vibe ended the turn early ({}).",
                        completed.stop_reason
                    ),
                );
            }
            self.handlers
                .event(ProviderEvent::NativeSession(completed_native_session(
                    request,
                    ExternalSessionSource::Vibe,
                    &completed.session_id,
                    &completed.text,
                )));
            self.end(Some(&turn), || {
                self.handlers
                    .event(ProviderEvent::FinalAnswerObserved(completed.text.clone()));
                self.handlers.event(ProviderEvent::Response(completed.text));
            });
            return Next::Done;
        }
        let stderr = js::trim(&result.stderr).to_string();
        let raw_stderr = (!stderr.is_empty()).then(|| stderr.clone());
        let failure = lock(&failure).clone();
        if is_vibe_auth_failure(&format!("{}\n{stderr}", failure.as_deref().unwrap_or(""))) {
            self.fail(
                Some(&turn),
                MISTRAL_VIBE_AUTH_MESSAGE.to_string(),
                raw_stderr,
                None,
            );
            return Next::Done;
        }
        if !turn.prompt_sent() {
            self.progress(
                "vibe-acp-fallback",
                RunProgressSource::Stderr,
                format!(
                    "vibe-acp could not start ({}); using headless Vibe, which cannot ask for approval in Ubume.",
                    failure.as_deref().unwrap_or("it exited early")
                ),
            );
            turn.run_microtasks();
            attempt.0.stopped().wait();
            let _ = executable;
            return if self.cancelled() {
                Next::Done
            } else {
                Next::Headless(resume_session_id)
            };
        }
        self.fail(
            Some(&turn),
            failure.unwrap_or_else(|| "Mistral Vibe exited before finishing the turn.".to_string()),
            raw_stderr,
            None,
        );
        Next::Done
    }

    /// Resolves Vibe, picks the transport and runs attempts until the run ends.
    fn start(self: &Arc<Self>) {
        let resolved = match &self.deps.resolve_executable {
            Some(resolve) => resolve(&self.request.workspace_root),
            None => resolve_vibe_executable(
                VibeResolveOptions {
                    cwd: Some(&self.request.workspace_root),
                    platform: None,
                    run_shell_command: None,
                    run_command: None,
                },
                &self.deps.host,
                &RealFiles,
            ),
        };
        let executable = match resolved {
            Err(error) => {
                let cancelled = self.cancelled();
                self.end(None, || {
                    if !cancelled {
                        self.handlers.event(VibeRun::error_event(error, None, None));
                    }
                });
                return;
            }
            Ok(_) if self.cancelled() => {
                self.finish();
                return;
            }
            Ok(None) => {
                self.fail(None, MISTRAL_VIBE_MISSING_MESSAGE.to_string(), None, None);
                return;
            }
            Ok(Some(executable)) => executable,
        };
        let request = &self.request;
        let reference = request
            .native_sessions
            .iter()
            .flatten()
            .rev()
            .find(|session| session.source == ExternalSessionSource::Vibe);
        let compatible = native_continuation(request, ExternalSessionSource::Vibe);
        if reference.is_some() && compatible.is_none() {
            self.progress(
                "vibe-recovery",
                RunProgressSource::Transcript,
                "Saved Vibe state does not match this chat and model; recovering its transcript into a fresh session."
                    .to_string(),
            );
        }
        let resume = compatible.map(|session| session.session_id);
        // Plan and read-only turns stay headless, where `--enabled-tools` is a hard limit.
        let acp_mode = match self.agent {
            _ if self.read_only => None,
            VibeAgent::Ask => None,
            VibeAgent::AcceptEdits => Some(VibeAcpMode::AcceptEdits),
            VibeAgent::SmartApprove => Some(VibeAcpMode::SmartApprove),
        };
        let acp = match acp_mode {
            Some(mode) if request.approval_surface == Some(ApprovalSurface::Interactive) => {
                resolve_vibe_acp_executable(&executable, &self.deps.host)
                    .map(|acp_executable| (mode, acp_executable))
            }
            _ => None,
        };
        let mut next = match acp {
            Some((mode, acp_executable)) => {
                self.run_acp_attempt(&executable, &acp_executable, mode, resume)
            }
            None => self.run_attempt(&executable, resume),
        };
        while let Next::Headless(resume) = next {
            next = self.run_attempt(&executable, resume);
        }
    }
}

/// Starts a Vibe run on a worker thread and returns the token that cancels it. Run control
/// reports when every process the run started is gone.
pub fn run_mistral_vibe(
    request: ProviderChatRequest,
    handlers: SharedRunHandlers,
    deps: MistralVibeDeps,
) -> CancelToken {
    let control = RunControl::new(handlers.as_ref());
    let execution = ProviderExecution::with_clock(
        &request,
        Arc::clone(&handlers),
        &deps.host,
        Arc::clone(&deps.timers),
    );
    let runner: VibeRunner = match &deps.runner {
        Some(runner) => Arc::clone(runner),
        None => {
            let host = deps.host.clone();
            Arc::new(move |spec, streams| {
                run_command(spec, streams, &host)
                    .map(|running| Box::new(running) as Box<dyn VibeProcess>)
            })
        }
    };
    let run = Arc::new(VibeRun {
        agent: vibe_agent_for(&request),
        read_only: is_vibe_read_only_turn(&request),
        request,
        handlers,
        execution,
        control,
        deps,
        runner,
        state: Mutex::new(RunState {
            allow_agent_flag: true,
            ..RunState::default()
        }),
    });
    let token = CancelToken::new();
    let cancelling = Arc::clone(&run);
    token.on_cancel(move || cancelling.cancel());
    let worker = Arc::clone(&run);
    let spawned = thread::Builder::new()
        .name("ubume-vibe-run".into())
        .spawn(move || worker.start());
    if let Err(error) = spawned {
        run.fail(
            None,
            format!("Mistral Vibe launch failed: {error}"),
            None,
            None,
        );
    }
    token
}
