//! Helpers for the tests of the model hooks: fake provider runtimes whose answers a test
//! controls, and readers of what the application showed.
#![allow(dead_code, reason = "each test file uses some of these")]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use ubume_cli::app::App;
use ubume_core::cancel::CancelToken;
use ubume_core::models::codex_model_capabilities::ReasoningEffortCapability;
use ubume_core::provider_launcher::types::ProviderId;
use ubume_core::provider_runtime::registry::ProviderRegistry;
use ubume_core::provider_runtime::types::{
    InventoryFreshness, ProviderBackendKind, ProviderModel, ProviderModelDiscoveryResult,
    ProviderModelSource, ProviderRoute, ProviderRouteValidationRequest,
    ProviderRouteValidationResult, ProviderRuntime, RefreshModelsOptions, RouteReadiness,
};
use ubume_core::session::types::TimelineEvent;
use ubume_json::Tri;

/// A model with nothing but a name.
pub fn model(id: &str) -> ProviderModel {
    ProviderModel {
        mistral_execution_class: None,
        execution_verified: None,
        provider_id: None,
        deployment: None,
        verified_at: None,
        available: Tri::Absent,
        capabilities: None,
        context_window: Tri::Absent,
        reasoning_control: None,
        id: id.to_string(),
        model_id: id.to_string(),
        label: id.to_string(),
        description: None,
        default_reasoning_level: None,
        supported_reasoning_levels: None,
        source: Some(ProviderModelSource::Discovered),
        canonical_id: None,
        family: None,
        version: None,
        is_fallback: None,
        discovery_kind: None,
        effort_source: None,
        effort_verified: None,
        raw: Tri::Absent,
    }
}

/// A model that offers these levels, the way a provider reports them.
pub fn with_levels(id: &str, levels: &[&str], default: Option<&str>) -> ProviderModel {
    let level = |id: &&str| ReasoningEffortCapability {
        id: (*id).to_string(),
        label: (*id).to_string(),
        description: None,
    };
    ProviderModel {
        supported_reasoning_levels: Some(levels.iter().map(level).collect()),
        default_reasoning_level: default.map(str::to_string),
        ..model(id)
    }
}

/// A model list as the catalog publishes it.
pub fn discovery(
    provider: ProviderId,
    kind: ProviderBackendKind,
    models: Vec<ProviderModel>,
) -> ProviderModelDiscoveryResult {
    ProviderModelDiscoveryResult {
        complete: Some(true),
        status: RouteReadiness::Ready,
        provider_id: provider,
        backend_kind: kind,
        models,
        message: None,
        diagnostics: None,
        local_backend: None,
        freshness: Some(InventoryFreshness::Verified),
        refresh_state: None,
        verified_at: None,
    }
}

/// A validation that says the route can be used.
pub fn ready(provider: ProviderId, kind: ProviderBackendKind) -> ProviderRouteValidationResult {
    ProviderRouteValidationResult {
        discovery: None,
        failure: None,
        status: RouteReadiness::Ready,
        provider_id: provider,
        backend_kind: kind,
        message: None,
        diagnostics: None,
    }
}

/// A validation that says the route cannot be used.
pub fn refused(
    provider: ProviderId,
    kind: ProviderBackendKind,
    message: &str,
) -> ProviderRouteValidationResult {
    ProviderRouteValidationResult {
        status: RouteReadiness::NotConfigured,
        message: Some(message.to_string()),
        ..ready(provider, kind)
    }
}

type Validate = dyn Fn(&ProviderRouteValidationRequest) -> Result<ProviderRouteValidationResult, String>
    + Send
    + Sync;

/// A provider whose model list and route checks a test decides.
pub struct FakeRuntime {
    id: ProviderId,
    kind: ProviderBackendKind,
    models: Mutex<Vec<ProviderModel>>,
    validate: Box<Validate>,
    /// The routes it was asked to check, in order.
    pub validations: Arc<Mutex<Vec<ProviderRoute>>>,
    /// How many times its model list was refreshed.
    pub refreshes: AtomicUsize,
    /// What a refresh fails with, when a test wants it to fail.
    pub refresh_failure: Mutex<Option<String>>,
    /// The models a refresh finds from now on.
    pub listed: Mutex<Option<Vec<ProviderModel>>>,
}

impl FakeRuntime {
    /// A provider that lists `models` and answers every check with `validate`.
    pub fn new(
        id: ProviderId,
        kind: ProviderBackendKind,
        models: Vec<ProviderModel>,
        validate: impl Fn(
            &ProviderRouteValidationRequest,
        ) -> Result<ProviderRouteValidationResult, String>
        + Send
        + Sync
        + 'static,
    ) -> Arc<FakeRuntime> {
        Arc::new(FakeRuntime {
            id,
            kind,
            models: Mutex::new(models),
            validate: Box::new(validate),
            validations: Arc::new(Mutex::new(Vec::new())),
            refreshes: AtomicUsize::new(0),
            refresh_failure: Mutex::new(None),
            listed: Mutex::new(None),
        })
    }

    /// Puts it in place of the registry's runtime for its provider.
    pub fn install(self: &Arc<Self>, registry: &ProviderRegistry) {
        registry.replace_runtime(Arc::clone(self) as Arc<dyn ProviderRuntime>);
    }

    fn list(&self) -> ProviderModelDiscoveryResult {
        discovery(
            self.id,
            self.kind,
            self.models.lock().expect("models").clone(),
        )
    }
}

impl ProviderRuntime for FakeRuntime {
    fn provider_id(&self) -> ProviderId {
        self.id
    }
    fn label(&self) -> String {
        format!("{:?}", self.id)
    }
    fn backend_kind(&self) -> ProviderBackendKind {
        self.kind
    }
    fn route_available(&self) -> bool {
        true
    }
    fn route_status(&self) -> String {
        "ready".to_string()
    }
    fn launch_available(&self) -> bool {
        false
    }
    fn validate_route(
        &self,
        request: &ProviderRouteValidationRequest,
        _cancel: &CancelToken,
    ) -> Option<Result<ProviderRouteValidationResult, String>> {
        self.validations
            .lock()
            .expect("validations")
            .push(request.route.clone());
        Some((self.validate)(request))
    }
    fn discover_models(&self) -> ProviderModelDiscoveryResult {
        self.list()
    }
    fn refresh_models(
        &self,
        _options: &RefreshModelsOptions,
        _cancel: &CancelToken,
    ) -> Option<Result<ProviderModelDiscoveryResult, String>> {
        self.refreshes.fetch_add(1, Ordering::SeqCst);
        if let Some(message) = self.refresh_failure.lock().expect("failure").clone() {
            return Some(Err(message));
        }
        if let Some(models) = self.listed.lock().expect("listed").clone() {
            *self.models.lock().expect("models") = models;
        }
        Some(Ok(self.list()))
    }
}

/// A gate that holds a fake provider's answer until a test lets it go.
pub struct Gate {
    open: Sender<()>,
    wait: Mutex<Receiver<()>>,
}

impl Gate {
    /// A closed gate.
    pub fn new() -> Arc<Gate> {
        let (open, wait) = channel();
        Arc::new(Gate {
            open,
            wait: Mutex::new(wait),
        })
    }

    /// Blocks the calling thread until the gate is opened.
    pub fn pass(&self) {
        let _ = self.wait.lock().expect("gate").recv();
    }

    /// Lets the waiting thread through.
    pub fn open(&self) {
        let _ = self.open.send(());
    }
}

/// Opens `gate` once the selection coordinator has announced `count` changes from now on. A
/// commit announces one, so a test that knows how many changes come before it can let a
/// held-back check answer right after the selection that overtook it has finished its work.
/// The thread that opens the gate is not the application's.
pub fn open_gate_after_changes(app: &mut App, gate: &Arc<Gate>, count: usize) {
    let (tell, told) = channel::<()>();
    let tell = Mutex::new(tell);
    app.state.selection_coordinator.subscribe(move || {
        let _ = tell.lock().expect("sender").send(());
    });
    let gate = Arc::clone(gate);
    std::thread::spawn(move || {
        for _ in 0..count {
            if told.recv().is_err() {
                return;
            }
        }
        gate.open();
    });
}

/// [`open_gate_after_changes`] for the first change.
pub fn open_gate_on_next_commit(app: &mut App, gate: &Arc<Gate>) {
    open_gate_after_changes(app, gate, 1);
}

/// What the transcript says: each notice as (kind, title, content), in order.
pub fn notices(app: &App) -> Vec<(&'static str, String, String)> {
    app.session
        .latest()
        .static_events
        .iter()
        .filter_map(|event| match event {
            TimelineEvent::System(event) => {
                Some(("system", event.title.clone(), event.content.clone()))
            }
            TimelineEvent::Error(event) => {
                Some(("error", event.title.clone(), event.content.clone()))
            }
            _ => None,
        })
        .collect()
}

/// The contents of the notices of one kind.
pub fn contents(app: &App, kind: &str) -> Vec<String> {
    notices(app)
        .into_iter()
        .filter(|notice| notice.0 == kind)
        .map(|notice| notice.2)
        .collect()
}
