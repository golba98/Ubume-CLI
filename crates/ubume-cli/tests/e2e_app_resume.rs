//! The reference's whole-app resume fixtures: `resumeReliabilityApp.tsx` (picker, cancel,
//! recovery-failure, save-failure), `claudeColdReadinessApp.tsx` (run, cancel) and
//! `localResumeReadinessApp.tsx`, driven by keys and read from the screen. Their tests are
//! `src/app/conversation/resumeReliability.test.ts`.
#![cfg(unix)]

mod app_conversation;
mod app_support;
mod e2e_app;
mod gaps_conversation;
mod gaps_run;

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use e2e_app::{Launch, Ui, Wrapped, host_in};
use ubume_core::Host;
use ubume_core::cancel::CancelToken;
use ubume_core::latch::Latch;
use ubume_core::provider_launcher::types::ProviderId;
use ubume_core::provider_launcher::workspace_config::get_provider_workspace_config_file;
use ubume_core::providers::types::{
    BackendAuthState, BackendProvider, BackendRunOptions, ProviderEvent, ProviderRunControl,
    SharedRunHandlers,
};
use ubume_core::workspace::conversation_store::ConversationRoute;
use ubume_testkit::{IsolatedEnv, LoopbackResponse, LoopbackServer};

// ---------------------------------------------------------------------------------------
// resumeReliabilityApp.tsx
// ---------------------------------------------------------------------------------------

/// What the stand-in provider was asked.
#[derive(Clone)]
struct Asked {
    history: String,
    cwd: String,
}

/// A provider that answers `CONTINUED_ANSWER` 30 ms after every prompt.
struct Continuing {
    calls: Mutex<Vec<Asked>>,
}

impl BackendProvider for Continuing {
    fn id(&self) -> &'static str {
        "codex-subprocess"
    }
    fn label(&self) -> String {
        "fixture".to_string()
    }
    fn description(&self) -> String {
        "offline".to_string()
    }
    fn auth_state(&self) -> BackendAuthState {
        BackendAuthState::Delegated
    }
    fn auth_label(&self) -> String {
        "offline".to_string()
    }
    fn status_message(&self) -> String {
        "offline".to_string()
    }
    fn supports_models(&self, _model: &str) -> bool {
        true
    }
    fn run(
        &self,
        _prompt: &str,
        options: BackendRunOptions,
        handlers: SharedRunHandlers,
    ) -> Option<CancelToken> {
        let history = ubume_json::to_string(&options.conversation_history).expect("json");
        self.calls.lock().expect("calls").push(Asked {
            history,
            cwd: options.workspace_root.clone(),
        });
        handlers.event(ProviderEvent::RunControl(ProviderRunControl {
            stopped: Latch::already_set(),
            steer: None,
        }));
        let token = CancelToken::new();
        let canceled = token.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            if !canceled.is_cancelled() {
                handlers.event(ProviderEvent::Response("CONTINUED_ANSWER".to_string()));
            }
        });
        Some(token)
    }
}

impl Continuing {
    fn count(&self) -> usize {
        self.calls.lock().expect("calls").len()
    }
    fn call(&self, index: usize) -> Asked {
        self.calls.lock().expect("calls")[index].clone()
    }
}

/// Two saved chats, `chat_a` and `chat_b`, as the fixture saves them.
fn seed_chats(host: &Host) {
    for id in ["a", "b"] {
        let suffix: &'static str = if id == "a" { "a" } else { "b" };
        let mut store = gaps_conversation::store(host, suffix);
        let mut entry = store
            .create_conversation(ConversationRoute {
                provider_id: Some("openai".to_string()),
                model_id: "gpt-5.4".to_string(),
                backend_kind: Some("codex-cli-auth".to_string()),
                reasoning: None,
                local_backend: None,
            })
            .expect("created");
        entry.metadata.title = format!("TITLE_{}", id.to_uppercase());
        entry.messages = vec![
            gaps_conversation::user(&format!("{id}_PROMPT")),
            gaps_conversation::assistant(&format!("{id}_ANSWER\n\n```ts\nconst {id} = true;\n```")),
        ];
        store.save(&entry).expect("saved");
    }
}

struct Resume {
    _env: IsolatedEnv,
    host: Host,
    provider: Arc<Continuing>,
    ui: Ui,
}

fn resume_app() -> Resume {
    let env = IsolatedEnv::new();
    let workspace = env.root().join("workspace with spaces");
    let host = host_in(
        &env,
        "workspace with spaces",
        &[("CODEX_WORKSPACE_ROOT", &workspace.display().to_string())],
    );
    seed_chats(&host);
    let provider = Arc::new(Continuing {
        calls: Mutex::default(),
    });
    let ui = Ui::start(
        &host,
        Launch::new()
            .args(&["--no-clear"])
            .provider(provider.clone())
            .size(100, 22),
    );
    ui.until_frame("Ask Ubume");
    Resume {
        _env: env,
        host,
        provider,
        ui,
    }
}

fn send(ui: &Ui, text: &str) {
    ui.keys(text);
    ui.keys("\r");
}

fn resume_to(ui: &Ui, id: &str) {
    send(ui, &format!("/resume chat_{id}"));
    ui.until(&format!("restored {id}"), |ui| {
        ui.frame().contains(&format!("{id}_ANSWER"))
    });
}

fn lock_held(host: &Host, resource: &str) -> bool {
    gaps_conversation::locked(host, resource)
}

#[test]
fn actual_app_resume_picker() {
    let app = resume_app();
    let (ui, provider, host) = (&app.ui, &app.provider, &app.host);
    send(ui, "/resume");
    ui.until("first-command selector", |ui| {
        ui.frame().contains("TITLE_A")
    });
    ui.keys("/TITLE_A");
    ui.keys("\r");
    ui.keys("\r");
    ui.until("picker restored complete dialogue", |ui| {
        ui.frame().contains("a_ANSWER")
    });
    assert_eq!(
        provider.count(),
        0,
        "history restoration must never launch a provider"
    );
    // The reference counts the input listeners of its stream here; what a port can show is
    // that reopening and closing the picker leaves the application as it was.
    for _ in 0..6 {
        send(ui, "/resume");
        ui.until("the picker", |ui| ui.frame().contains("TITLE_B"));
        ui.keys("\u{1b}");
        ui.until("the picker closed", |ui| !ui.frame().contains("TITLE_B"));
    }
    send(ui, "continue A");
    ui.until("continuation executes once", |_| provider.count() == 1);
    let call = provider.call(0);
    assert!(call.history.contains("a_ANSWER"), "{}", call.history);
    assert!(!call.history.contains("b_ANSWER"), "{}", call.history);
    assert_eq!(call.cwd, host.cwd);
    ui.until("continuation persisted", |_| {
        gaps_conversation::load(host, "chat_a").is_some_and(|record| {
            record
                .messages
                .iter()
                .any(|message| message.content == "CONTINUED_ANSWER")
        })
    });
    resume_to(ui, "b");
    assert!(
        !ui.frame().contains("a_ANSWER"),
        "old transcript cannot leak into session B\n{}",
        ui.describe()
    );
    assert_eq!(provider.count(), 1);
    assert_eq!(
        gaps_conversation::store(host, "unused").list().len(),
        2,
        "selection cannot create duplicate conversations"
    );
    ui.dispose();
}

/// What stands in for the recovery of `chat_b`'s files, which the reference replaces.
fn stand_in_recovery(host: &Host, scenario: &str) -> Option<String> {
    let journal = format!(
        "{}/restore.json",
        gaps_conversation::checkpoint_dir(host, "chat_b")
    );
    let folder = std::path::Path::new(&journal).parent().expect("a folder");
    std::fs::create_dir_all(folder).expect("created");
    if scenario == "recovery-failure" {
        // A journal of a version nobody wrote fails the recovery with a message.
        std::fs::write(&journal, r#"{"version":2,"operations":[]}"#).expect("written");
        None
    } else {
        // A pipe: the recovery waits in the middle of its work until it is written.
        let made = std::process::Command::new("mkfifo").arg(&journal).status();
        assert!(made.expect("mkfifo runs").success());
        Some(journal)
    }
}

fn cancel_or_failure(scenario: &str) {
    let app = resume_app();
    let (ui, provider, host) = (&app.ui, &app.provider, &app.host);
    resume_to(ui, "a");
    let journal = stand_in_recovery(host, scenario);
    send(ui, "/resume chat_b");
    if let Some(journal) = &journal {
        ui.until("target preparation began", |ui| {
            ui.ask(|app| app.state.recovery) && lock_held(host, "execution")
        });
        ui.escape();
        // Releases the recovery, which finds its switch gone.
        std::fs::write(journal, r#"{"version":1,"operations":[]}"#).expect("released");
        ui.until("the recovery is over", |ui| {
            !ui.ask(|app| app.state.recovery)
        });
        ui.until("target lease released", |_| !lock_held(host, "chat_b"));
    } else {
        ui.until("failed preparation visible", |ui| {
            ui.frame().contains("Invalid recovery journal.")
        });
        ui.until("target lease released", |_| !lock_held(host, "chat_b"));
        // The reference puts the real recovery back: the journal that failed is not there.
        let journal = format!(
            "{}/restore.json",
            gaps_conversation::checkpoint_dir(host, "chat_b")
        );
        std::fs::remove_file(journal).expect("the journal");
    }
    assert!(
        lock_held(host, "chat_a"),
        "active lease survives failure or cancellation"
    );
    assert!(!lock_held(host, "chat_b"), "target lease released");
    assert_eq!(provider.count(), 0);
    send(ui, "continue original");
    ui.until("original conversation remains usable", |_| {
        provider.count() == 1
    });
    let call = provider.call(0);
    assert!(call.history.contains("a_ANSWER"), "{}", call.history);
    assert!(!call.history.contains("b_ANSWER"), "{}", call.history);
    ui.dispose();
}

#[test]
fn actual_app_resume_cancel() {
    cancel_or_failure("cancel");
}

#[test]
fn actual_app_resume_recovery_failure() {
    cancel_or_failure("recovery-failure");
}

#[test]
fn actual_app_resume_save_failure() {
    let app = resume_app();
    let (ui, provider, host) = (&app.ui, &app.provider, &app.host);
    resume_to(ui, "a");
    // Saving chat_a fails from now on: a file stands where its folder should be.
    gaps_conversation::break_saving(host, "chat_a");
    send(ui, "/clear");
    ui.until_output("Clear failed");
    assert!(lock_held(host, "chat_a"));
    // Saving works again.
    let folder = gaps_conversation::conversation_dir(host, "chat_a");
    std::fs::remove_file(&folder).expect("the blocking file");
    send(ui, "continue retained");
    ui.until("failed clear retains active chat", |_| {
        provider.count() == 1
    });
    assert!(provider.call(0).history.contains("a_ANSWER"));
    ui.dispose();
}

// ---------------------------------------------------------------------------------------
// claudeColdReadinessApp.tsx
// ---------------------------------------------------------------------------------------

/// What the cold Claude fixture counts, with the gate that holds discovery open.
#[derive(Default)]
struct Cold {
    refresh_started: AtomicBool,
    release: AtomicBool,
    discovered: AtomicBool,
    started: AtomicU32,
    run_before_discovery: AtomicBool,
    run_was_wrong: AtomicBool,
}

fn cold_claude(cancel: bool) {
    let env = IsolatedEnv::new();
    let host = host_in(&env, "project", &[]);
    app_support::write(
        &get_provider_workspace_config_file(
            &host,
            &ubume_core::workspace::workspace_root::resolve_workspace_root(&host),
            false,
        ),
        r#"{"activeRoute":{"providerId":"anthropic","modelId":"haiku","reasoning":"low","backendKind":"claude-code-auth"}}"#,
    );
    let cold = Arc::new(Cold::default());
    let model: ubume_core::provider_runtime::types::ProviderModel = ubume_json::from_str(
        r#"{"id":"haiku","modelId":"haiku","label":"Verified Claude","description":null,"source":"discovered","effortVerified":true,"supportedReasoningLevels":[{"id":"low","label":"Low","description":null}],"defaultReasoningLevel":"low","reasoningControl":{"kind":"levels","levels":[{"id":"low","label":"Low","description":null}],"default":"low","transport":"parameter"}}"#,
    )
    .expect("a model");
    let hold = Arc::clone(&cold);
    let ui = Ui::start(
        &host,
        Launch::new()
            .args(&["--no-clear"])
            .size(100, 24)
            .registry(move |registry| {
                let (for_refresh, for_run) = (Arc::clone(&hold), Arc::clone(&hold));
                Wrapped::install(registry, ProviderId::Anthropic, |mut wrapped| {
                    let backend = wrapped.inner.backend_kind();
                    let ready = move |models: Vec<_>| {
                        ubume_core::provider_runtime::types::ProviderModelDiscoveryResult {
                            complete: None,
                            status: ubume_core::provider_runtime::types::RouteReadiness::Ready,
                            provider_id: ProviderId::Anthropic,
                            backend_kind: backend,
                            models,
                            message: None,
                            diagnostics: None,
                            local_backend: None,
                            freshness: None,
                            refresh_state: None,
                            verified_at: None,
                        }
                    };
                    wrapped.configured = Some(true);
                    let empty = ready;
                    wrapped.discover = Some(Arc::new(move || empty(Vec::new())));
                    wrapped.refresh = Some(Arc::new(move |_, _| {
                        for_refresh.refresh_started.store(true, Ordering::SeqCst);
                        let start = std::time::Instant::now();
                        while !for_refresh.release.load(Ordering::SeqCst)
                            && start.elapsed() < e2e_app::limit()
                        {
                            std::thread::sleep(Duration::from_millis(5));
                        }
                        for_refresh.discovered.store(true, Ordering::SeqCst);
                        let mut found = ready(vec![model.clone()]);
                        found.freshness =
                            Some(ubume_core::provider_runtime::types::InventoryFreshness::Verified);
                        Some(Ok(found))
                    }));
                    wrapped.run = Some(Arc::new(move |request, handlers| {
                        // The route must not be judged before discovery completed.
                        if !for_run.discovered.load(Ordering::SeqCst) {
                            for_run.run_before_discovery.store(true, Ordering::SeqCst);
                        }
                        let right = request.route.reasoning.as_deref() == Some("low")
                            && request
                                .model_descriptor
                                .as_ref()
                                .is_some_and(|model| model.label == "Verified Claude");
                        if !right {
                            for_run.run_was_wrong.store(true, Ordering::SeqCst);
                        }
                        for_run.started.fetch_add(1, Ordering::SeqCst);
                        handlers.event(ProviderEvent::Response("COLD_CLAUDE_EXECUTED".to_string()));
                        Some(CancelToken::new())
                    }));
                    wrapped
                });
            }),
    );
    ui.keys("hello");
    ui.keys("\r");
    ui.until("discovery under way", |_| {
        cold.refresh_started.load(Ordering::SeqCst)
    });
    if cancel {
        assert!(
            !cold.discovered.load(Ordering::SeqCst),
            "cancellation happens during pending discovery"
        );
        ui.keys("\u{3}");
        ui.until("the run is canceled", |ui| !ui.ask(|app| app.busy()));
        cold.release.store(true, Ordering::SeqCst);
        ui.until("discovery finished", |_| {
            cold.discovered.load(Ordering::SeqCst)
        });
        // Nothing may start after discovery came in: this checks that nothing happens.
        std::thread::sleep(Duration::from_millis(450));
        assert_eq!(
            cold.started.load(Ordering::SeqCst),
            0,
            "cancel during discovery must never start a provider later"
        );
    } else {
        cold.release.store(true, Ordering::SeqCst);
        ui.until("cold Claude executes after model readiness", |ui| {
            ui.frame().contains("COLD_CLAUDE_EXECUTED")
        });
        assert_eq!(cold.started.load(Ordering::SeqCst), 1);
    }
    assert!(
        !cold.run_before_discovery.load(Ordering::SeqCst),
        "cold fallback must never reject before discovery completes"
    );
    assert!(
        !cold.run_was_wrong.load(Ordering::SeqCst),
        "the run lacked the verified model"
    );
    ui.dispose();
}

#[test]
fn actual_app_cold_claude_effort_discovery_run() {
    cold_claude(false);
}

#[test]
fn actual_app_cold_claude_effort_discovery_cancel() {
    cold_claude(true);
}

// ---------------------------------------------------------------------------------------
// localResumeReadinessApp.tsx
// ---------------------------------------------------------------------------------------

#[test]
fn actual_app_cold_local_resume_waits_for_discovery_and_remains_executable() {
    let server = LoopbackServer::start(|request| {
        // The server answers a probe a little late, as the fixture's does.
        std::thread::sleep(Duration::from_millis(100));
        if request.path.contains("/api/v1/") {
            LoopbackResponse::json(
                200,
                &ubume_json::json!({"models": [{
                    "type": "llm",
                    "key": "fixture",
                    "capabilities": {"trained_for_tool_use": false},
                    "loaded_instances": [{"id": "fixture", "config": {"context_length": 8192}}]
                }]}),
            )
        } else {
            LoopbackResponse::json(200, &ubume_json::json!({"data": [{"id": "fixture"}]}))
        }
    });
    let env = IsolatedEnv::new();
    let host = host_in(
        &env,
        "project",
        &[("CODEX_WORKSPACE_ROOT", &env.project().display().to_string())],
    );
    let workspace = ubume_core::workspace::workspace_root::resolve_workspace_root(&host);
    app_support::write(
        &get_provider_workspace_config_file(&host, &workspace, false),
        &format!(
            r#"{{"activeRoute":{{"providerId":"local","modelId":"fixture","backendKind":"local-openai-compatible","localBackend":"lm-studio"}},"providers":{{"local":{{"localBackend":"lm-studio","baseUrl":"{}/v1","currentModel":"fixture","interactionMode":"chat"}}}}}}"#,
            server.url()
        ),
    );
    let mut store = gaps_conversation::store(&host, "cold-local");
    let mut entry = store
        .create_conversation(ConversationRoute {
            provider_id: Some("local".to_string()),
            model_id: "fixture".to_string(),
            backend_kind: Some("local-openai-compatible".to_string()),
            reasoning: None,
            local_backend: Some(ubume_core::provider_launcher::types::LocalBackendId::LmStudio),
        })
        .expect("created");
    entry.messages = vec![
        gaps_conversation::user("previous"),
        gaps_conversation::assistant("SAVED_LOCAL_ANSWER"),
    ];
    store.save(&entry).expect("saved");
    let id = entry.metadata.id.clone();
    let runs = Arc::new(AtomicU32::new(0));
    let counted = Arc::clone(&runs);
    let ui = Ui::start(
        &host,
        Launch::new()
            .args(&["--resume", &id, "--model", "fixture", "--no-clear"])
            .size(100, 22)
            .registry(move |registry| {
                Wrapped::install(registry, ProviderId::Local, |mut wrapped| {
                    wrapped.run = Some(Arc::new(move |_, handlers| {
                        counted.fetch_add(1, Ordering::SeqCst);
                        handlers.event(ProviderEvent::Response(
                            "CONTINUED_LOCAL_ANSWER".to_string(),
                        ));
                        Some(CancelToken::new())
                    }));
                    wrapped
                });
            }),
    );
    ui.until("cold Local history restored", |ui| {
        ui.frame().contains("SAVED_LOCAL_ANSWER")
    });
    let requests = server.requests();
    assert!(!requests.is_empty());
    assert!(
        requests.iter().all(|request| request.method != "POST"),
        "restoring a session must never submit inference"
    );
    assert_eq!(runs.load(Ordering::SeqCst), 0);
    assert!(
        !ui.frame().contains("Original route unavailable"),
        "{}",
        ui.describe()
    );
    send(&ui, "continue");
    ui.until("cold Local route can execute", |ui| {
        ui.frame().contains("CONTINUED_LOCAL_ANSWER")
    });
    assert_eq!(runs.load(Ordering::SeqCst), 1);
    ui.dispose();
}
