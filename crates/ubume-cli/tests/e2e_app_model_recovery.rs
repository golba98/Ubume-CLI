//! The reference's `src/app/models/modelRecoveryApp.test.ts` with its fixture
//! `src/test/fixtures/modelRecoveryApp.tsx`: the whole application over mocked provider
//! runtimes, recovering from an unavailable model through the picker and the provider list.
//! Every scenario runs as a process of its own, as in the reference. The fixture's optional
//! asciicast recording (`UBUME_TEST_CAPTURE`) is not ported: it is a demo aid, not a check.
#![cfg(unix)]

mod app_support;
mod e2e_app;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use e2e_app::{Launch, Run, Ui};
use ubume_core::Host;
use ubume_core::cancel::CancelToken;
use ubume_core::latch::Latch;
use ubume_core::provider_launcher::types::ProviderId;
use ubume_core::provider_launcher::workspace_config::get_provider_workspace_config_file;
use ubume_core::provider_runtime::failures::{ProviderFailure, ProviderFailureKind};
use ubume_core::provider_runtime::registry::ProviderRegistry;
use ubume_core::provider_runtime::types::{
    ProviderBackendKind, ProviderChatRequest, ProviderModel, ProviderModelDiscoveryResult,
    ProviderRouteValidationRequest, ProviderRouteValidationResult, ProviderRuntime,
    RefreshModelsOptions, RouteReadiness,
};
use ubume_core::providers::types::{ProviderEvent, ProviderRunControl, SharedRunHandlers};
use ubume_core::workspace::workspace_root::resolve_workspace_root;

fn actual_app(steps: &[&str]) {
    Run::new().scenarios(steps);
}

#[test]
fn actual_app_unavailable_google_request_picker_working_model_successful_request() {
    actual_app(&["recover"]);
}

#[test]
fn actual_app_unavailable_google_other_provider_google_picker_successful_request() {
    actual_app(&["switch-provider"]);
}

#[test]
fn actual_app_restart_after_a_failed_model_selection_preserves_recovery_controls() {
    actual_app(&["fail-only", "restart-recover"]);
}

#[test]
fn actual_app_interactive_recovery_supersedes_the_initial_cli_model_override() {
    actual_app(&["cli-override"]);
}

#[test]
fn actual_app_authentication_never_locks_provider_or_model_navigation() {
    actual_app(&["authentication"]);
}

#[test]
fn actual_app_rate_never_locks_provider_or_model_navigation() {
    actual_app(&["rate"]);
}

#[test]
fn actual_app_retry_delay_never_locks_provider_or_model_navigation() {
    actual_app(&["retry-delay"]);
}

#[test]
fn actual_app_quota_never_locks_provider_or_model_navigation() {
    actual_app(&["quota"]);
}

#[test]
fn actual_app_network_never_locks_provider_or_model_navigation() {
    actual_app(&["network"]);
}

#[test]
fn actual_app_temporary_never_locks_provider_or_model_navigation() {
    actual_app(&["temporary"]);
}

#[test]
fn actual_app_all_unavailable_never_locks_provider_or_model_navigation() {
    actual_app(&["all-unavailable"]);
}

#[test]
fn actual_app_catalog_failure_never_locks_provider_or_model_navigation() {
    actual_app(&["catalog-failure"]);
}

#[test]
fn actual_app_a_request_error_cannot_steal_focus_from_an_already_open_model_picker() {
    actual_app(&["error-while-picker"]);
}

// ---------------------------------------------------------------------------------------
// The scenarios, in the process that runs them
// ---------------------------------------------------------------------------------------

/// What the fixture mocks, by scenario.
#[derive(Clone)]
struct Mocks {
    scenario: String,
    transient: Option<&'static str>,
    empty_catalog: bool,
    calls: Arc<Mutex<Vec<String>>>,
    /// Set by the test once the picker is open: the `error-while-picker` request fails then.
    release: Arc<AtomicBool>,
}

impl Mocks {
    fn new(scenario: &str) -> Mocks {
        let transient = match scenario {
            "authentication" => Some("Authentication expired; sign in"),
            "rate" | "retry-delay" => Some("Rate limit exceeded (HTTP 429)"),
            "quota" => Some("Quota exhausted"),
            "network" => Some("Network error ECONNRESET"),
            "temporary" => Some("Temporary service outage (HTTP 503)"),
            _ => None,
        };
        Mocks {
            scenario: scenario.to_string(),
            transient,
            empty_catalog: matches!(scenario, "all-unavailable" | "catalog-failure"),
            calls: Arc::default(),
            release: Arc::new(AtomicBool::new(false)),
        }
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().expect("calls").clone()
    }
}

/// A provider's own runtime with the fixture's replacements: every model operation is local.
struct Mocked {
    inner: Arc<dyn ProviderRuntime>,
    provider: ProviderId,
    mocks: Mocks,
}

fn model(id: &str, available: bool) -> ProviderModel {
    ubume_json::from_str(&format!(
        r#"{{"id":"{id}","modelId":"{id}","label":"{id}","description":null,"defaultReasoningLevel":null,"supportedReasoningLevels":null,"source":"discovered"{}}}"#,
        if available { "" } else { r#","available":false"# }
    ))
    .expect("a model")
}

impl Mocked {
    fn failing_catalog(&self) -> bool {
        self.provider == ProviderId::Google && self.mocks.scenario == "catalog-failure"
    }

    fn snapshot(&self) -> ProviderModelDiscoveryResult {
        let ids: Vec<&str> = match self.provider {
            ProviderId::Google => vec!["gemini-withdrawn", "gemini-working"],
            ProviderId::Anthropic => vec!["anthropic-working"],
            ProviderId::Openai => vec!["openai-working"],
            ProviderId::Mistral => vec!["mistral-working"],
            _ => vec!["local-working"],
        };
        let unavailable =
            self.provider == ProviderId::Google && self.mocks.scenario == "all-unavailable";
        let models = if self.failing_catalog() {
            Vec::new()
        } else {
            ids.into_iter().map(|id| model(id, !unavailable)).collect()
        };
        ProviderModelDiscoveryResult {
            complete: Some(true),
            status: RouteReadiness::Ready,
            provider_id: self.provider,
            backend_kind: self.inner.backend_kind(),
            models,
            message: None,
            diagnostics: None,
            local_backend: None,
            freshness: Some(ubume_core::provider_runtime::types::InventoryFreshness::Verified),
            refresh_state: None,
            verified_at: None,
        }
    }
}

impl ProviderRuntime for Mocked {
    fn provider_id(&self) -> ProviderId {
        self.provider
    }
    fn label(&self) -> String {
        self.inner.label()
    }
    fn model_picker_label(&self) -> Option<String> {
        self.inner.model_picker_label()
    }
    fn backend_kind(&self) -> ProviderBackendKind {
        self.inner.backend_kind()
    }
    fn route_available(&self) -> bool {
        self.inner.route_available()
    }
    fn route_status(&self) -> String {
        self.inner.route_status()
    }
    fn route_setup_message(&self) -> Option<String> {
        self.inner.route_setup_message()
    }
    fn launch_available(&self) -> bool {
        self.inner.launch_available()
    }
    fn is_route_configured(&self) -> Option<bool> {
        Some(true)
    }
    fn validate_route(
        &self,
        _request: &ProviderRouteValidationRequest,
        _cancel: &CancelToken,
    ) -> Option<Result<ProviderRouteValidationResult, String>> {
        Some(Ok(ProviderRouteValidationResult {
            discovery: None,
            failure: None,
            status: RouteReadiness::Ready,
            provider_id: self.provider,
            backend_kind: self.inner.backend_kind(),
            message: None,
            diagnostics: None,
        }))
    }
    fn discover_models(&self) -> ProviderModelDiscoveryResult {
        self.snapshot()
    }
    fn refresh_models(
        &self,
        _options: &RefreshModelsOptions,
        _cancel: &CancelToken,
    ) -> Option<Result<ProviderModelDiscoveryResult, String>> {
        let mut snapshot = self.snapshot();
        if self.failing_catalog() {
            snapshot.status = RouteReadiness::NotConfigured;
            snapshot.freshness =
                Some(ubume_core::provider_runtime::types::InventoryFreshness::Unverified);
            snapshot.refresh_state =
                Some(ubume_core::provider_runtime::types::ModelRefreshState::Failed);
            snapshot.message =
                Some("Model catalog service failed. Change provider or refresh.".to_string());
        }
        Some(Ok(snapshot))
    }
    fn run(
        &self,
        request: ProviderChatRequest,
        handlers: SharedRunHandlers,
    ) -> Option<CancelToken> {
        let model = request.route.model_id.clone();
        self.mocks
            .calls
            .lock()
            .expect("calls")
            .push(format!("{}:{model}", self.provider));
        handlers.event(ProviderEvent::RunControl(ProviderRunControl {
            stopped: Latch::already_set(),
            steer: None,
        }));
        let mocks = self.mocks.clone();
        let provider = self.provider;
        std::thread::spawn(move || {
            if mocks.scenario == "error-while-picker" {
                let start = std::time::Instant::now();
                while !mocks.release.load(Ordering::SeqCst) && start.elapsed() < e2e_app::limit() {
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
            if model == "gemini-withdrawn" {
                let failure = (mocks.scenario == "retry-delay").then(|| {
                    Box::new(ProviderFailure {
                        kind: ProviderFailureKind::RateLimit,
                        message: "Rate limit exceeded".to_string(),
                        retryable: true,
                        retry_after_ms: Some(5000.0),
                        elapsed_ms: None,
                        timeout_phase: None,
                    })
                });
                handlers.event(ProviderEvent::Error {
                    message: mocks.transient.map(str::to_string).unwrap_or_else(|| {
                        "MODEL_NOT_FOUND: model gemini-withdrawn is unavailable for this account."
                            .to_string()
                    }),
                    raw_output: None,
                    failure,
                });
            } else {
                handlers.event(ProviderEvent::Response(format!(
                    "MOCK_SUCCESS:{provider}:{model}"
                )));
            }
        });
        Some(CancelToken::new())
    }
}

fn mock_every_provider(registry: &ProviderRegistry, mocks: &Mocks) {
    for provider in [
        ProviderId::Google,
        ProviderId::Anthropic,
        ProviderId::Openai,
        ProviderId::Mistral,
        ProviderId::Local,
    ] {
        let inner = registry.get_provider_runtime(provider);
        registry.replace_runtime(Arc::new(Mocked {
            inner,
            provider,
            mocks: mocks.clone(),
        }));
    }
}

fn saved(host: &Host) -> ubume_core::provider_launcher::types::ProviderWorkspaceConfig {
    app_support::saved_config(host)
}

fn current_model(host: &Host, provider: ProviderId) -> Option<String> {
    saved(host).providers?.get(&provider)?.current_model.clone()
}

fn command(ui: &Ui, text: &str) {
    ui.keys("\u{15}");
    ui.keys(text);
    ui.keys("\r");
}

fn picker_open(ui: &Ui) -> bool {
    let frame = ui.frame();
    frame.contains("Select model") && frame.contains("gemini-working")
}

/// `>` and then whitespace and then `gemini-working`, as `/>\s+gemini-working/` finds.
fn working_model_highlighted(frame: &str) -> bool {
    frame.match_indices('>').any(|(index, _)| {
        let rest = &frame[index + 1..];
        let trimmed = rest.trim_start();
        trimmed.len() < rest.len() && trimmed.starts_with("gemini-working")
    })
}

fn choose_working_model(ui: &Ui, host: &Host, mocks: &Mocks) {
    ui.until("Google recovery picker", picker_open);
    // The first picker frame can precede its input subscription: look for the highlight
    // before Enter, pressing End until it shows.
    let start = std::time::Instant::now();
    while !working_model_highlighted(&ui.frame()) {
        assert!(
            start.elapsed() < e2e_app::limit(),
            "working model highlighted\n{}",
            ui.describe()
        );
        ui.keys("\u{1b}[F");
        std::thread::sleep(Duration::from_millis(70));
    }
    ui.keys("\r");
    ui.until("working model activated", |ui| {
        !picker_open(ui) && ui.frame().contains("gemini-working")
    });
    command(ui, "say hello");
    ui.until_output("MOCK_SUCCESS:google:gemini-working");
    let _ = (host, mocks);
}

fn providers_menu(ui: &Ui, downs: usize) {
    command(ui, "/providers");
    ui.keys("\u{1b}[H");
    for _ in 0..downs {
        ui.keys("\u{1b}[B");
    }
    ui.keys("\r");
}

#[test]
fn scenario_child() {
    let Some((scenario, host)) = e2e_app::child_scenario() else {
        return;
    };
    let known = [
        "recover",
        "switch-provider",
        "fail-only",
        "restart-recover",
        "cli-override",
        "authentication",
        "rate",
        "retry-delay",
        "quota",
        "network",
        "temporary",
        "all-unavailable",
        "catalog-failure",
        "error-while-picker",
    ];
    assert!(
        known.contains(&scenario.as_str()),
        "Unknown model recovery scenario: {scenario}"
    );
    let mocks = Mocks::new(&scenario);
    // A saved route to the withdrawn model, unless an earlier start saved one.
    let workspace = resolve_workspace_root(&host);
    let file = get_provider_workspace_config_file(&host, &workspace, false);
    if saved(&host).active_route.is_none() {
        app_support::write(
            &file,
            r#"{"activeRoute":{"providerId":"google","modelId":"gemini-withdrawn","backendKind":"antigravity-cli-auth"},"providers":{"google":{"backendKind":"antigravity-cli-auth","currentModel":"gemini-withdrawn"},"anthropic":{"currentModel":"anthropic-working"}}}"#,
        );
    }
    let args: &[&str] = if scenario == "cli-override" {
        &["--model", "gemini-withdrawn"]
    } else {
        &[]
    };
    let for_registry = mocks.clone();
    let ui = Ui::start(
        &host,
        Launch::new()
            .args(args)
            .size(120, 35)
            .registry(move |registry| mock_every_provider(registry, &for_registry)),
    );
    run_recovery(&ui, &host, &mocks, &scenario);
    ui.dispose();
    println!(
        "{{\"scenario\":\"{scenario}\",\"calls\":{:?}}}",
        mocks.calls()
    );
}

fn run_recovery(ui: &Ui, host: &Host, mocks: &Mocks, scenario: &str) {
    ui.until_frame("gemini-withdrawn");
    if mocks.empty_catalog {
        command(ui, "/model");
        ui.until("empty or failed catalog stays usable", |ui| {
            let frame = ui.frame();
            frame.contains("Select model")
                && [
                    "No models",
                    "No Google models",
                    "catalog service failed",
                    "Unavailable",
                ]
                .iter()
                .any(|text| frame.contains(text))
        });
        ui.keys("\u{1b}");
        // A lone Escape is told from the start of a key sequence by waiting: the reference
        // pauses here, and so does a person.
        ui.until("the picker is closed", |ui| {
            !ui.frame().contains("Select model")
        });
        providers_menu(ui, 1);
        command(ui, "say hello");
        ui.until_output("MOCK_SUCCESS:anthropic:anthropic-working");
        return;
    }
    let failure = mocks
        .transient
        .unwrap_or("unavailable or unsupported for this account");
    if scenario != "restart-recover" {
        command(ui, "say hello");
        if scenario == "error-while-picker" {
            ui.until("the request started", |_| mocks.calls().len() == 1);
            command(ui, "/model");
            ui.until("the picker is open", picker_open);
            mocks.release.store(true, Ordering::SeqCst);
        }
        ui.until(&format!("recoverable API error {failure:?}"), |ui| {
            ui.output().contains(failure)
        });
        assert_eq!(mocks.calls(), ["google:gemini-withdrawn"]);
        assert_eq!(
            current_model(host, ProviderId::Google).as_deref(),
            Some("gemini-withdrawn")
        );
    }
    if mocks.transient.is_some() {
        command(ui, "say hello again");
        if scenario == "retry-delay" {
            ui.until_output("Retry later");
            assert_eq!(mocks.calls().len(), 1);
        } else {
            ui.until("transient failure permits manual retry", |_| {
                mocks.calls().len() == 2
            });
        }
    }
    if scenario == "fail-only" {
        return;
    }
    if scenario == "switch-provider" {
        providers_menu(ui, 1);
        command(ui, "say hello");
        ui.until_output("MOCK_SUCCESS:anthropic:anthropic-working");
        providers_menu(ui, 2);
        // Returning to a rejected preference opens its catalog without retrying it.
        let retried = mocks
            .calls()
            .iter()
            .filter(|call| call.as_str() == "google:gemini-withdrawn")
            .count();
        assert_eq!(retried, 1);
    } else if scenario != "error-while-picker" {
        command(ui, "/model");
    }
    choose_working_model(ui, host, mocks);
    assert_eq!(
        saved(host).active_route.map(|route| route.model_id),
        Some("gemini-working".to_string())
    );
    assert_eq!(
        current_model(host, ProviderId::Anthropic).as_deref(),
        Some("anthropic-working")
    );
}
