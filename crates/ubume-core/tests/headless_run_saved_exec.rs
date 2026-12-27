//! `run_saved_exec` against scripted providers in a throwaway data folder: what a saved turn
//! records, and the ordering rules around interrupts, late reports, failed saves and locks.
//! The provider is injected through a pre-resolved execution context, so no real tool runs.
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use tempfile::TempDir;
use ubume_core::config::launch_args::{LaunchArgs, parse_launch_args};
use ubume_core::config::layered_config::{
    ConfigLayerReport, ConfigLayerStatus, FieldSources, LayeredConfigDiagnostics,
    LayeredConfigResult,
};
use ubume_core::config::runtime_config::resolve_runtime_config;
use ubume_core::config::runtime_types::RuntimeConfig;
use ubume_core::env::{Env, Platform};
use ubume_core::headless::command_result::{CommandIo, OutputStream};
use ubume_core::headless::context::{
    HeadlessExecutionContext, ResolveExecutionContextOptions, SavedProviderSessions,
    resolve_execution_context,
};
use ubume_core::headless::saved_exec::{
    SavedExecOptions, SavedExecResult, append_crash_interrupted_answer, run_saved_exec,
    run_status_for_exit_code,
};
use ubume_core::host::Host;
use ubume_core::http::SystemHttp;
use ubume_core::provider_launcher::types::{ProviderId, ProviderWorkspaceConfig};
use ubume_core::provider_launcher::workspace_config::get_provider_workspace_config_file;
use ubume_core::provider_runtime::registry::ProviderRegistry;
use ubume_core::provider_runtime::types::{ProviderBackendKind, ProviderRoute};
use ubume_core::providers::types::{
    BackendAuthState, BackendProvider, BackendRunOptions, ProviderEvent, SharedRunHandlers,
};
use ubume_core::session::types::{RunStatus, TimelineEvent};
use ubume_core::workspace::app_data::resolve_ubume_conversation_dir;
use ubume_core::workspace::conversation_store::{
    ConversationMessageRole, ConversationRecord, ConversationStore, ConversationStoreOptions,
};
use ubume_core::workspace::ownership::inspect_ownership;
use ubume_core::{CancelToken, SystemClock};

type RunFn =
    dyn Fn(&str, BackendRunOptions, SharedRunHandlers) -> Option<CancelToken> + Send + Sync;

struct Mock {
    run: Box<RunFn>,
}

impl BackendProvider for Mock {
    fn id(&self) -> &'static str {
        "codex-subprocess"
    }
    fn label(&self) -> String {
        "Mock Codex".into()
    }
    fn description(&self) -> String {
        "Mock provider".into()
    }
    fn auth_state(&self) -> BackendAuthState {
        BackendAuthState::Delegated
    }
    fn auth_label(&self) -> String {
        "Mock".into()
    }
    fn status_message(&self) -> String {
        "Mock".into()
    }
    fn supports_models(&self, _model: &str) -> bool {
        true
    }
    fn run(
        &self,
        prompt: &str,
        options: BackendRunOptions,
        handlers: SharedRunHandlers,
    ) -> Option<CancelToken> {
        (self.run)(prompt, options, handlers)
    }
}

struct World {
    _temp: TempDir,
    host: Host,
    registry: ProviderRegistry,
    workspace: String,
}

impl World {
    fn new() -> World {
        let temp = tempfile::Builder::new()
            .prefix("saved-exec")
            .tempdir()
            .expect("a temporary folder");
        let root = fs::canonicalize(temp.path()).expect("a canonical root");
        let workspace = root.join("ws");
        fs::create_dir_all(&workspace).expect("a workspace");
        let pairs = vec![
            ("HOME".to_string(), root.join("home").display().to_string()),
            (
                "UBUME_DATA_DIR".to_string(),
                root.join("data").display().to_string(),
            ),
            ("UBUME_UPDATE_CHECK".to_string(), "0".to_string()),
        ];
        let host = Host::new(
            Platform::Linux,
            Env::from_pairs(Platform::Linux, pairs),
            &root.join("home").display().to_string(),
            &workspace.display().to_string(),
        );
        let registry =
            ProviderRegistry::new(host.clone(), Arc::new(SystemHttp), Arc::new(SystemClock));
        World {
            _temp: temp,
            host,
            registry,
            workspace: workspace.display().to_string(),
        }
    }

    /// The folder holding this workspace's conversations.
    fn data_root(&self) -> PathBuf {
        PathBuf::from(resolve_ubume_conversation_dir(&self.host, &self.workspace))
    }

    fn context(
        &self,
        run: impl Fn(&str, BackendRunOptions, SharedRunHandlers) -> Option<CancelToken>
        + Send
        + Sync
        + 'static,
    ) -> Arc<HeadlessExecutionContext> {
        self.context_with(ProviderWorkspaceConfig::default(), run)
    }

    fn context_with(
        &self,
        config: ProviderWorkspaceConfig,
        run: impl Fn(&str, BackendRunOptions, SharedRunHandlers) -> Option<CancelToken>
        + Send
        + Sync
        + 'static,
    ) -> Arc<HeadlessExecutionContext> {
        let runtime = RuntimeConfig {
            provider: "codex-subprocess".into(),
            model: "gpt-5.4-mini".into(),
            reasoning_level: "medium".into(),
            ..RuntimeConfig::default()
        };
        let resolved = resolve_runtime_config(&runtime, Platform::Linux);
        Arc::new(HeadlessExecutionContext {
            layered: LayeredConfigResult {
                runtime,
                diagnostics: LayeredConfigDiagnostics {
                    project_root: self.workspace.clone(),
                    project_trusted: true,
                    selected_profile: None,
                    selected_profile_source: None,
                    cli_overrides: Vec::new(),
                    layers: vec![ConfigLayerReport {
                        label: "test".into(),
                        status: ConfigLayerStatus::Loaded,
                        path: None,
                        reason: None,
                    }],
                    ignored_entries: Vec::new(),
                    field_sources: FieldSources::new("test"),
                },
            },
            config,
            route: ProviderRoute {
                provider_id: ProviderId::Openai,
                model_id: "gpt-5.4-mini".into(),
                backend_kind: ProviderBackendKind::CodexCliAuth,
                reasoning: Some("medium".into()),
                local_backend: None,
            },
            picked_reasoning: None,
            runtime: resolved,
            provider: Arc::new(Mock { run: Box::new(run) }),
            saved_sessions: Arc::new(Mutex::new(SavedProviderSessions::default())),
        })
    }

    fn options(&self, context: Arc<HeadlessExecutionContext>) -> SavedExecOptions {
        SavedExecOptions {
            prompt: "hello".into(),
            launch_args: LaunchArgs::default(),
            workspace_root: self.workspace.clone(),
            context: Some(context),
            ..SavedExecOptions::default()
        }
    }

    fn run(&self, options: SavedExecOptions) -> (Result<SavedExecResult, String>, String, String) {
        let (stdout, out) = OutputStream::capture();
        let (stderr, err) = OutputStream::capture();
        let result = run_saved_exec(&self.registry, options, &CommandIo { stdout, stderr })
            .map_err(|failure| failure.message().to_string());
        (result, out.text(), err.text())
    }

    fn store(&self) -> ConversationStore {
        ConversationStore::new(
            &self.host,
            &self.workspace,
            ConversationStoreOptions::default(),
        )
    }

    fn only_record(&self) -> ConversationRecord {
        let mut store = self.store();
        let listed = store.list();
        assert_eq!(listed.len(), 1, "exactly one conversation is saved");
        store
            .load(&listed[0].metadata.id)
            .expect("the saved conversation loads")
    }

    fn locked(&self, resource: &str) -> bool {
        inspect_ownership(&self.host, &self.workspace, resource)
            .expect("the lock can be inspected")
            .locked
    }
}

fn idle() -> Option<CancelToken> {
    Some(CancelToken::new())
}

fn run_status(record: &ConversationRecord) -> RunStatus {
    record
        .session
        .as_ref()
        .and_then(|session| {
            session.events.iter().rev().find_map(|event| match event {
                TimelineEvent::Run(run) => Some(run.status),
                _ => None,
            })
        })
        .expect("a run event")
}

fn answer(record: &ConversationRecord) -> String {
    record
        .session
        .as_ref()
        .and_then(|session| {
            session.events.iter().rev().find_map(|event| match event {
                TimelineEvent::Assistant(answer) => Some(answer.full_content()),
                _ => None,
            })
        })
        .unwrap_or_default()
}

/// The folder holding the one saved conversation's `snapshot.json`.
fn chat_dir(root: &Path) -> PathBuf {
    fn walk(dir: &Path, found: &mut Option<PathBuf>) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, found);
            } else if path.file_name().is_some_and(|name| name == "snapshot.json") {
                *found = path.parent().map(Path::to_path_buf);
            }
        }
    }
    let mut found = None;
    walk(root, &mut found);
    found.expect("a saved snapshot")
}

fn set_mode(path: &Path, mode: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).expect("permissions change");
}

// ─── Ports of savedExec.test.ts ──────────────────────────────────────────────────────────

/// A record of one finished exchange, edited into the shape of a crashed run: the run is
/// `status`, the user's message is last when `last_is_user`, and the answer was streaming.
fn crashed_record(world: &World, status: RunStatus, last_is_user: bool) -> ConversationRecord {
    let context = world.context(|_, _, handlers| {
        handlers.event(ProviderEvent::Response("final".into()));
        idle()
    });
    let (result, _, _) = world.run(world.options(context));
    result.expect("the run is saved");
    let mut record = world.only_record();
    if last_is_user {
        let popped = record.messages.pop().expect("an assistant message");
        assert_eq!(popped.role, ConversationMessageRole::Assistant);
    }
    let session = record.session.as_mut().expect("a workbench");
    for event in &mut session.events {
        match event {
            TimelineEvent::Run(run) => run.status = status,
            TimelineEvent::Assistant(answer) => {
                answer.content = "stale".into();
                answer.content_chunks = vec!["par".into(), "tial".into()];
            }
            _ => {}
        }
    }
    record
}

#[test]
fn a_crash_interrupted_partial_answer_is_restored_into_history_exactly_once() {
    let world = World::new();
    let mut crashed = crashed_record(&world, RunStatus::Running, true);
    let before = crashed.messages.len();
    append_crash_interrupted_answer(&mut crashed);
    let last = crashed.messages.last().expect("a message");
    assert_eq!(last.role, ConversationMessageRole::Assistant);
    assert_eq!(
        last.content,
        "partial\n\n[Run interrupted before session closed]"
    );
    assert_eq!(crashed.messages.len(), before + 1);
    append_crash_interrupted_answer(&mut crashed);
    assert_eq!(
        crashed.messages.len(),
        before + 1,
        "the last message is now the assistant's"
    );
}

#[test]
fn finished_runs_and_already_answered_turns_are_left_alone() {
    let world = World::new();
    let mut finished = crashed_record(&world, RunStatus::Completed, true);
    let count = finished.messages.len();
    append_crash_interrupted_answer(&mut finished);
    assert_eq!(finished.messages.len(), count);

    let other = World::new();
    let mut answered = crashed_record(&other, RunStatus::Running, false);
    let count = answered.messages.len();
    append_crash_interrupted_answer(&mut answered);
    assert_eq!(answered.messages.len(), count);
}

#[test]
fn exit_codes_map_onto_persisted_run_statuses() {
    assert_eq!(run_status_for_exit_code(0), RunStatus::Completed);
    assert_eq!(run_status_for_exit_code(130), RunStatus::Canceled);
    for code in [1, 2, 3] {
        assert_eq!(run_status_for_exit_code(code), RunStatus::Failed);
    }
}

// ─── Persistence and locks ───────────────────────────────────────────────────────────────

#[test]
fn a_saved_run_records_the_turn_and_releases_both_locks() {
    let world = World::new();
    let context = world.context(|_, _, handlers| {
        handlers.event(ProviderEvent::AssistantDelta("Hello ".into()));
        handlers.event(ProviderEvent::Response("Hello world".into()));
        idle()
    });
    let (result, stdout, _) = world.run(world.options(context));
    let result = result.expect("the run succeeds");
    assert_eq!(result.result.exit_code, 0);
    assert_eq!(stdout, "Hello world");
    let id = result.session_id.expect("a session id");
    let record = world.only_record();
    assert_eq!(record.metadata.id, id);
    assert_eq!(run_status(&record), RunStatus::Completed);
    assert_eq!(answer(&record), "Hello world");
    assert_eq!(record.messages.len(), 2);
    assert!(!world.locked("execution"));
    assert!(!world.locked(&id));
}

/// Configured keys never reach standard output, standard error or the returned text, whichever
/// way the provider produces them, and the caller is told which secrets were configured.
#[test]
fn configured_secrets_are_redacted_from_both_streams_and_the_result_and_reported() {
    let world = World::new();
    let config: ProviderWorkspaceConfig = ubume_json::from_str(
        r#"{"providers":{"local":{"apiKey":"super-secret-key-1"}},"legacyProviderData":{"old":{"apiKey":"legacy-secret-2"}}}"#,
    )
    .expect("a configuration");
    let context = world.context_with(config, |_, _, handlers| {
        handlers.event(ProviderEvent::AssistantDelta(
            "key super-secret-key-1 and legacy-secret-2 and Bearer abcdef123456 ".into(),
        ));
        handlers.event(ProviderEvent::Response(
            "final super-secret-key-1 sk-ant-abcdefghijklmnop".into(),
        ));
        idle()
    });
    let reported = Arc::new(Mutex::new(Vec::<String>::new()));
    let mut options = world.options(context);
    let sink = Arc::clone(&reported);
    options.on_secrets = Some(Arc::new(move |secrets: &[String]| {
        sink.lock().unwrap().extend_from_slice(secrets);
    }));
    let (result, stdout, stderr) = world.run(options);
    let result = result.expect("the run succeeds");
    for shown in [&stdout, &stderr] {
        assert!(!shown.contains("super-secret-key-1"), "{shown}");
        assert!(!shown.contains("legacy-secret-2"), "{shown}");
        assert!(!shown.contains("abcdef123456"), "{shown}");
    }
    assert!(stdout.contains("[redacted]"), "{stdout}");
    let text = result.result.text.expect("the answer");
    assert_eq!(text, "final [redacted] [redacted]");
    assert_eq!(
        *reported.lock().unwrap(),
        ["super-secret-key-1", "legacy-secret-2"]
    );
}

#[test]
fn no_save_writes_nothing_and_still_releases_the_execution_lock() {
    let world = World::new();
    let context = world.context(|_, _, handlers| {
        handlers.event(ProviderEvent::Response("ok".into()));
        idle()
    });
    let mut options = world.options(context);
    options.no_save = true;
    let (result, stdout, _) = world.run(options);
    let result = result.expect("the run succeeds");
    assert_eq!(result.result.exit_code, 0);
    assert_eq!(result.session_id, None);
    assert_eq!(stdout, "ok");
    assert!(world.store().list().is_empty());
    assert!(!world.locked("execution"));
}

#[test]
fn a_busy_execution_lock_refuses_the_run_with_exit_3() {
    let world = World::new();
    let clock = SystemClock;
    let mut lease = ubume_core::workspace::ownership::acquire_ownership(
        &world.host,
        &world.workspace,
        "execution",
        &clock,
    )
    .expect("the lock is free");
    let started = Arc::new(AtomicUsize::new(0));
    let flag = Arc::clone(&started);
    let context = world.context(move |_, _, _| {
        flag.fetch_add(1, Ordering::SeqCst);
        idle()
    });
    let (result, _, _) = world.run(world.options(context));
    lease.release().expect("the lease is released");
    let message = result.expect_err("the run is refused");
    assert!(!message.is_empty());
    assert_eq!(started.load(Ordering::SeqCst), 0);
}

// ─── Interrupts ──────────────────────────────────────────────────────────────────────────

#[test]
fn an_interrupt_while_the_provider_starts_still_saves_a_canceled_turn() {
    let world = World::new();
    let signal = CancelToken::new();
    let trigger = signal.clone();
    let context = world.context(move |_, _, _| {
        trigger.cancel();
        idle()
    });
    let mut options = world.options(context);
    options.signal = Some(signal);
    let (result, _, _) = world.run(options);
    let result = result.expect("the interrupted run is reported, not failed");
    assert_eq!(result.result.exit_code, 130);
    let record = world.only_record();
    assert_eq!(run_status(&record), RunStatus::Canceled);
    assert!(!world.locked("execution"));
    assert!(!world.locked(&record.metadata.id));
}

#[test]
fn an_interrupt_while_the_provider_streams_saves_the_partial_answer() {
    let world = World::new();
    let signal = CancelToken::new();
    let trigger = signal.clone();
    let context = world.context(move |_, _, handlers| {
        handlers.event(ProviderEvent::AssistantDelta("partial".into()));
        let trigger = trigger.clone();
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(20));
            trigger.cancel();
        });
        idle()
    });
    let mut options = world.options(context);
    options.signal = Some(signal);
    let (result, stdout, _) = world.run(options);
    let result = result.expect("the interrupted run is reported");
    assert_eq!(result.result.exit_code, 130);
    assert_eq!(stdout, "partial");
    let record = world.only_record();
    assert_eq!(run_status(&record), RunStatus::Canceled);
    assert_eq!(answer(&record), "partial");
    assert!(!world.locked("execution"));
    assert!(!world.locked(&record.metadata.id));
}

#[test]
fn an_interrupt_after_the_response_does_not_change_the_saved_outcome() {
    let world = World::new();
    let signal = CancelToken::new();
    let trigger = signal.clone();
    let context = world.context(move |_, _, handlers| {
        handlers.event(ProviderEvent::Response("done".into()));
        trigger.cancel();
        idle()
    });
    let mut options = world.options(context);
    options.signal = Some(signal);
    let (result, _, _) = world.run(options);
    let result = result.expect("the run is reported");
    assert_eq!(result.result.exit_code, 0);
    let record = world.only_record();
    assert_eq!(run_status(&record), RunStatus::Completed);
    assert_eq!(answer(&record), "done");
    assert!(!world.locked("execution"));
    assert!(!world.locked(&record.metadata.id));
}

#[test]
fn an_already_cancelled_signal_saves_a_canceled_turn_without_starting_the_provider() {
    let world = World::new();
    let signal = CancelToken::new();
    signal.cancel();
    let started = Arc::new(AtomicUsize::new(0));
    let flag = Arc::clone(&started);
    let context = world.context(move |_, _, _| {
        flag.fetch_add(1, Ordering::SeqCst);
        idle()
    });
    let mut options = world.options(context);
    options.signal = Some(signal);
    let (result, _, _) = world.run(options);
    assert_eq!(result.expect("reported").result.exit_code, 130);
    assert_eq!(started.load(Ordering::SeqCst), 0);
    let record = world.only_record();
    assert_eq!(run_status(&record), RunStatus::Canceled);
    assert!(!world.locked("execution"));
    assert!(!world.locked(&record.metadata.id));
}

// ─── Ordering after the final save ───────────────────────────────────────────────────────

#[test]
fn nothing_is_saved_after_the_final_save_even_when_the_provider_reports_late() {
    let world = World::new();
    let context = world.context(|_, _, handlers| {
        handlers.event(ProviderEvent::Response("answer".into()));
        let token = CancelToken::new();
        token.on_cancel(move || {
            thread::spawn(move || {
                thread::sleep(Duration::from_millis(40));
                handlers.event(ProviderEvent::AssistantDelta(" late".into()));
                handlers.event(ProviderEvent::Response("late answer".into()));
            });
        });
        Some(token)
    });
    let (result, _, _) = world.run(world.options(context));
    assert_eq!(result.expect("saved").result.exit_code, 0);
    let snapshot = chat_dir(&world.data_root()).join("snapshot.json");
    let at_return = fs::read(&snapshot).expect("a snapshot");
    // Longer than the streaming debounce, so a write that was still due would have landed.
    thread::sleep(Duration::from_millis(600));
    assert_eq!(fs::read(&snapshot).expect("a snapshot"), at_return);
    assert_eq!(answer(&world.only_record()), "answer");
}

// ─── Failed saves ────────────────────────────────────────────────────────────────────────

#[test]
fn a_failed_streaming_save_is_reported_on_stderr_and_does_not_abort_the_run() {
    let world = World::new();
    let data = world.data_root();
    let context = world.context(move |_, _, handlers| {
        let dir = chat_dir(&data);
        set_mode(&dir, 0o500);
        handlers.event(ProviderEvent::AssistantDelta("streamed".into()));
        // Past the debounce, so the write was attempted while the folder refused it.
        thread::sleep(Duration::from_millis(500));
        set_mode(&dir, 0o700);
        handlers.event(ProviderEvent::Response("streamed".into()));
        idle()
    });
    let (result, stdout, stderr) = world.run(world.options(context));
    assert_eq!(result.expect("the run completes").result.exit_code, 0);
    assert_eq!(stdout, "streamed");
    assert!(stderr.contains("[ubume exec] save:"), "stderr: {stderr}");
    assert_eq!(answer(&world.only_record()), "streamed");
    assert!(!world.locked("execution"));
}

#[test]
fn a_failed_final_save_is_reported_to_the_caller_and_leaves_no_lock_behind() {
    let world = World::new();
    let data = world.data_root();
    let dir_slot: Arc<Mutex<Option<PathBuf>>> = Arc::default();
    let slot = Arc::clone(&dir_slot);
    let context = world.context(move |_, _, handlers| {
        let dir = chat_dir(&data);
        *slot.lock().expect("lock") = Some(dir.clone());
        handlers.event(ProviderEvent::Response("answer".into()));
        set_mode(&dir, 0o500);
        idle()
    });
    let (result, _, _) = world.run(world.options(context));
    let dir = dir_slot
        .lock()
        .expect("lock")
        .clone()
        .expect("the provider ran");
    set_mode(&dir, 0o700);
    assert!(result.is_err(), "the final save failure reaches the caller");
    assert!(!world.locked("execution"));
    let record = world.only_record();
    assert!(!world.locked(&record.metadata.id));
}

#[test]
fn file_change_rows_are_saved_apart_from_the_commands() {
    let world = World::new();
    let context = world.context(|_, _, handlers| {
        let tool = |id: String, command: &str, details: serde_json::Value| {
            handlers.event(ProviderEvent::ToolActivity(
                serde_json::from_value(serde_json::json!({
                    "id": id, "command": command, "status": "completed", "startedAt": 0.0,
                    "details": details
                }))
                .expect("a tool activity"),
            ));
        };
        for n in 0..250 {
            tool(
                format!("f{n}"),
                "Updated x",
                serde_json::json!({"kind": "edit"}),
            );
        }
        for n in 0..1001 {
            tool(
                format!("c{n}"),
                "ls",
                serde_json::json!({"kind": "command"}),
            );
        }
        handlers.event(ProviderEvent::Response("done".into()));
        idle()
    });
    let (result, _, _) = world.run(world.options(context));
    result.expect("the run succeeds");
    let record = world.only_record();
    let run = record
        .session
        .as_ref()
        .expect("a session")
        .events
        .iter()
        .find_map(|event| match event {
            TimelineEvent::Run(run) => Some(run),
            _ => None,
        })
        .expect("a run");
    let count = |command: &str| {
        run.tool_activities
            .iter()
            .filter(|tool| tool.command == command)
            .count()
    };
    assert_eq!((count("Updated x"), count("ls")), (200, 1000));
    let summary = record.messages[1]
        .activity_summary
        .as_deref()
        .expect("a summary");
    assert!(summary.starts_with("completed: ls\n"));
    assert!(!summary.contains("Updated x"));
}

#[test]
fn a_saved_run_records_the_picked_level_and_not_an_inherited_one() {
    let world = World::new();
    // The mock context runs on `medium`, which nobody picked.
    let context = world.context(|_, _, handlers| {
        handlers.event(ProviderEvent::Response("done".into()));
        idle()
    });
    let (result, _, _) = world.run(world.options(context));
    result.expect("the run is saved");
    assert_eq!(world.only_record().metadata.reasoning, None);
}

#[test]
fn a_resumed_chat_without_a_level_does_not_take_the_one_saved_for_its_model() {
    let world = World::new();
    let context = world.context(|_, _, handlers| {
        handlers.event(ProviderEvent::Response("done".into()));
        idle()
    });
    let (result, _, _) = world.run(world.options(context));
    result.expect("the run is saved");
    let mut chat = world.only_record();
    chat.metadata.provider_id = Some("anthropic".into());
    chat.metadata.backend_kind = Some("claude-code-auth".into());
    chat.metadata.model_id = "opus".into();
    chat.metadata.reasoning = None;
    let settings = get_provider_workspace_config_file(&world.host, &world.workspace, false);
    fs::create_dir_all(Path::new(&settings).parent().expect("a folder")).expect("a folder");
    fs::write(
        &settings,
        r#"{"providers":{"anthropic":{"models":{
            "opus":{"reasoningPreference":"high"},
            "sonnet":{"reasoningPreference":"low"}}}}}"#,
    )
    .expect("settings are written");
    let level = |launch: &[&str], saved: Option<&ConversationRecord>| {
        let launch = launch.iter().map(|arg| arg.to_string()).collect::<Vec<_>>();
        resolve_execution_context(
            &world.registry,
            &world.workspace,
            &parse_launch_args(&launch).expect("a command line"),
            ResolveExecutionContextOptions {
                provider_id: saved.is_none().then(|| "anthropic".to_string()),
                saved,
                inspect: true,
            },
        )
        .expect("a context")
        .route
        .reasoning
    };
    assert_eq!(level(&[], Some(&chat)), None);
    // A new chat, and another model, take what was saved for the model.
    assert_eq!(level(&["--model", "opus"], None).as_deref(), Some("high"));
    assert_eq!(
        level(&["--model", "sonnet"], Some(&chat)).as_deref(),
        Some("low")
    );
}

#[test]
fn a_later_report_of_a_tool_keeps_what_the_earlier_one_said() {
    let world = World::new();
    let context = world.context(|_, _, handlers| {
        for report in [
            r#"{"id":"t","command":"read a.rs","status":"running","startedAt":0.0,
                "details":{"kind":"read","target":"a.rs"}}"#,
            r#"{"id":"t","command":"read a.rs","status":"completed","startedAt":0.0,
                "details":{"exitCode":0}}"#,
        ] {
            handlers.event(ProviderEvent::ToolActivity(
                ubume_json::from_str(report).expect("a tool activity"),
            ));
        }
        handlers.event(ProviderEvent::Response("done".into()));
        idle()
    });
    let (result, _, _) = world.run(world.options(context));
    result.expect("the run is saved");
    let record = world.only_record();
    let session = record.session.expect("a workbench");
    let details = session
        .events
        .iter()
        .find_map(|event| match event {
            TimelineEvent::Run(run) => run.tool_activities.first(),
            _ => None,
        })
        .map(|activity| activity.details.clone())
        .expect("the tool");
    assert_eq!(details.target.as_deref(), Some("a.rs"));
    assert!(details.kind.is_some());
    assert_eq!(details.exit_code, Some(0));
}
