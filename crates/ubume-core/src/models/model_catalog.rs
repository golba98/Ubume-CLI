//! The model lists the pickers show, one owner for how fresh each provider's list is and in
//! which order refreshes may publish.
//!
//! Lists are kept per provider, and for Local per connection, under an identity of the
//! connection that never holds credentials. Refreshes for the same connection share one
//! request; a newer request, a connection change or a shutdown supersedes an older one, and
//! only the current request may publish. A refresh that fails keeps the models it had,
//! marked unverified. This is separate from the session's model evidence and from the disk
//! caches.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, LazyLock, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use indexmap::IndexMap;
use sha2::{Digest, Sha256};
use ubume_json::{Object, Tri, Value};

use crate::cancel::{CallbackId, CancelToken};
use crate::clock::{Clock, Millis};
use crate::config::settings::get_codex_home;
use crate::host::Host;
use crate::latch::Latch;
use crate::provider_launcher::local_backend::resolve_local_backend;
use crate::provider_launcher::local_connection::local_connection_identity_salted;
use crate::provider_launcher::types::{
    LocalBackendId, ProviderId, ProviderWorkspaceConfig, ProviderWorkspaceOverride,
};
use crate::provider_runtime::failures::js_string_to_number;
use crate::provider_runtime::types::{
    DiagnosticValue, InventoryFreshness, ModelRefreshState, ProviderModel,
    ProviderModelDiscoveryResult, ProviderModelSource, ProviderRuntime, RefreshModelsOptions,
    RouteReadiness,
};

/// How long a refresh may take before it is abandoned, unless the catalog is built with
/// another limit.
pub const DEFAULT_REFRESH_TIMEOUT: Duration = Duration::from_secs(20);

/// How long a confirmed list stays fresh: Local servers change often.
const LOCAL_TTL_MS: Millis = 30_000.0;
const REMOTE_TTL_MS: Millis = 300_000.0;

/// How long to wait before retrying a failed refresh when the provider does not say.
const DEFAULT_RETRY_MS: Millis = 5_000.0;

const CANCELED_MESSAGE: &str =
    "Model discovery canceled or timed out; cached models are unverified.";
const FAILED_MESSAGE: &str = "Model discovery failed; cached models are unverified.";

/// What a catalog lookup or refresh is about: the workspace, the provider's saved settings
/// and, for Local, which server.
#[derive(Debug, Clone, Default)]
pub struct CatalogContext {
    /// The workspace folder.
    pub cwd: String,
    /// The provider's saved settings for this workspace.
    pub provider_config: Option<ProviderWorkspaceOverride>,
    /// Local settings used when `provider_config` is absent.
    pub local_config: Tri<ProviderWorkspaceOverride>,
    /// The local server, for Local.
    pub local_backend: Option<LocalBackendId>,
    /// Cancelling this stops the refresh this context starts.
    pub signal: Option<CancelToken>,
    /// Asks the provider again even when the list is fresh or a retry is not due.
    pub force_refresh: Option<bool>,
}

impl CatalogContext {
    /// A context for `cwd` with nothing else set.
    pub fn new(cwd: &str) -> CatalogContext {
        CatalogContext {
            cwd: cwd.to_string(),
            ..CatalogContext::default()
        }
    }

    fn forced(&self) -> bool {
        self.force_refresh == Some(true)
    }

    /// The saved settings that describe the connection.
    fn config(&self) -> Option<&ProviderWorkspaceOverride> {
        self.provider_config.as_ref().or(self.local_config.value())
    }
}

/// A random salt drawn once per process, so connection identities never leave it.
static SALT: LazyLock<[u8; 32]> = LazyLock::new(|| {
    let mut salt = [0u8; 32];
    if getrandom::fill(&mut salt).is_err() {
        salt[..16].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
        salt[16..].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
    }
    salt
});

fn hex(digest: impl AsRef<[u8]>) -> String {
    digest
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// An environment variable as the reference reads it with `||`: unset and empty both fall
/// back.
fn env_or(host: &Host, name: &str, fallback: impl FnOnce() -> String) -> String {
    host.env
        .get(name)
        .filter(|value| !value.is_empty())
        .map_or_else(fallback, str::to_string)
}

/// The files whose contents identify a provider's sign-in and settings: Vibe's
/// configuration, Antigravity's settings, Claude Code's credentials and settings (including
/// the system-wide managed file), or Codex's sign-in.
pub fn identity_files(host: &Host, provider: ProviderId, cwd: &str) -> Vec<String> {
    let home = host.home.as_str();
    match provider {
        ProviderId::Mistral => {
            let vibe = env_or(host, "VIBE_HOME", || host.join(&[home, ".vibe"]));
            vec![
                host.join(&[&vibe, "config.toml"]),
                host.join(&[&vibe, ".env"]),
                host.join(&[cwd, ".vibe", "config.toml"]),
                host.join(&[cwd, ".vibe", ".env"]),
            ]
        }
        ProviderId::Google => {
            vec![host.join(&[home, ".gemini", "antigravity-cli", "settings.json"])]
        }
        ProviderId::Anthropic => {
            let claude = env_or(host, "CLAUDE_CONFIG_DIR", || host.join(&[home, ".claude"]));
            let managed = if host.platform.is_windows() {
                let program_files = host.env.get("ProgramFiles").unwrap_or("C:\\Program Files");
                host.join(&[program_files, "ClaudeCode", "managed-settings.json"])
            } else if host.platform.is_macos() {
                "/Library/Application Support/ClaudeCode/managed-settings.json".to_string()
            } else {
                "/etc/claude-code/managed-settings.json".to_string()
            };
            vec![
                host.join(&[&claude, ".credentials.json"]),
                host.join(&[&claude, "settings.json"]),
                host.join(&[cwd, ".claude", "settings.json"]),
                host.join(&[cwd, ".claude", "settings.local.json"]),
                managed,
            ]
        }
        ProviderId::Openai => vec![host.join(&[&get_codex_home(host), "auth.json"])],
        _ => Vec::new(),
    }
}

fn env_value(host: &Host, name: &str) -> Value {
    host.env
        .get(name)
        .map_or(Value::Null, |value| Value::String(value.to_string()))
}

/// The environment variables that change which account or endpoint a provider reaches.
fn auth_evidence(host: &Host, provider: ProviderId) -> Value {
    let whole_env = || {
        Value::Object(
            host.env
                .iter()
                .map(|(name, value)| (name.to_string(), Value::String(value.to_string())))
                .collect(),
        )
    };
    let when = |wanted: ProviderId, value: &dyn Fn() -> Value| {
        if provider == wanted {
            value()
        } else {
            Value::Null
        }
    };
    let anthropic = || {
        let mut names = vec![
            "CLAUDE_CONFIG_DIR".to_string(),
            "CLAUDE_CODE_EFFORT_LEVEL".to_string(),
            "CLAUDE_CODE_USE_BEDROCK".to_string(),
            "CLAUDE_CODE_USE_VERTEX".to_string(),
            "CLAUDE_CODE_USE_FOUNDRY".to_string(),
        ];
        for family in ["FABLE", "OPUS", "SONNET", "HAIKU"] {
            names.push(format!("ANTHROPIC_DEFAULT_{family}_MODEL"));
        }
        Value::Array(names.iter().map(|name| env_value(host, name)).collect())
    };
    Value::Array(vec![
        env_value(host, "MISTRAL_API_KEY"),
        env_value(host, "MISTRAL_BASE_URL"),
        when(ProviderId::Mistral, &whole_env),
        env_value(host, "VIBE_EXECUTABLE"),
        env_value(host, "VIBE_HOME"),
        env_value(host, "CLAUDE_EXECUTABLE"),
        env_value(host, "CODEX_EXECUTABLE"),
        env_value(host, "AGY_EXECUTABLE"),
        when(ProviderId::Google, &|| Value::String(host.home.clone())),
        when(ProviderId::Google, &|| env_value(host, "PATH")),
        env_value(host, "ANTHROPIC_BASE_URL"),
        env_value(host, "ANTHROPIC_API_KEY"),
        when(ProviderId::Anthropic, &anthropic),
        env_value(host, "CODEX_HOME"),
        env_value(host, "UBUME_LOCAL_BASE_URL"),
        env_value(host, "OPENAI_BASE_URL"),
        env_value(host, "OPENAI_API_BASE"),
        env_value(host, "OPENAI_API_KEY"),
        env_value(host, "UBUME_LOCAL_API_KEY"),
        env_value(host, "UNSLOTH_STUDIO_URL"),
        env_value(host, "UNSLOTH_API_KEY"),
    ])
}

/// An identity of the connection a provider's model list belongs to, valid only in this
/// process: the workspace, the saved connection settings (not the chosen model), the
/// contents of the sign-in and settings files, and the environment that picks an account or
/// endpoint. Credentials are hashed, never kept.
pub fn catalog_context_key(host: &Host, provider: ProviderId, context: &CatalogContext) -> String {
    catalog_context_key_salted(&SALT[..], host, provider, context, &|path| {
        std::fs::read(path).ok()
    })
}

/// [`catalog_context_key`] with a given salt (used for the Local connection identity too)
/// and a given way to read files, so tests can compare identities across processes without
/// touching files outside their own folder.
pub fn catalog_context_key_salted(
    salt: &[u8],
    host: &Host,
    provider: ProviderId,
    context: &CatalogContext,
    read_file: &dyn Fn(&str) -> Option<Vec<u8>>,
) -> String {
    let config = context.config();
    if provider == ProviderId::Local {
        let backend = context
            .local_backend
            .or_else(|| config.and_then(|config| config.local_backend))
            .unwrap_or(LocalBackendId::LmStudio);
        let identity = local_connection_identity_salted(salt, config, backend, host);
        let text = ubume_json::stringify(&Value::Array(vec![
            Value::String(context.cwd.clone()),
            Value::String(identity),
        ]));
        return hex(Sha256::digest(text.as_bytes()));
    }
    let mut connection = match config.map(ubume_json::to_value) {
        Some(Ok(Value::Object(record))) => record,
        _ => Object::new(),
    };
    for key in ["currentModel", "currentReasoning", "models"] {
        connection.shift_remove(key);
    }
    let file_identity: Vec<Value> = identity_files(host, provider, &context.cwd)
        .iter()
        .map(|path| {
            Value::String(read_file(path).map_or_else(
                || "missing".to_string(),
                |bytes| {
                    let mut hash = Sha256::new();
                    hash.update(salt);
                    hash.update(&bytes);
                    hex(hash.finalize())
                },
            ))
        })
        .collect();
    let mut record = Object::new();
    record.insert("provider".into(), Value::String(provider.id().into()));
    record.insert("cwd".into(), Value::String(context.cwd.clone()));
    record.insert("config".into(), Value::Object(connection));
    record.insert("fileIdentity".into(), Value::Array(file_identity));
    record.insert("auth".into(), auth_evidence(host, provider));
    if let Some(backend) = context.local_backend {
        record.insert("localBackend".into(), Value::String(backend.id().into()));
    }
    let mut hash = Sha256::new();
    hash.update(salt);
    hash.update(ubume_json::stringify(&Value::Object(record)).as_bytes());
    hex(hash.finalize())
}

/// The connection identity of `provider_id` as configured in `config`. Every validation,
/// rejection and retry delay recorded for a model is keyed by this, so everything that
/// records or reads that evidence must derive it here. For Local the server follows
/// [`resolve_local_backend`]; pass the route's own server when the key describes a route.
pub fn provider_connection_key(
    host: &Host,
    provider_id: ProviderId,
    cwd: &str,
    config: &ProviderWorkspaceConfig,
    route_local_backend: Option<LocalBackendId>,
) -> String {
    let context = CatalogContext {
        cwd: cwd.to_string(),
        provider_config: config
            .providers
            .as_ref()
            .and_then(|providers| providers.get(&provider_id))
            .cloned(),
        local_backend: (provider_id == ProviderId::Local)
            .then(|| resolve_local_backend(config, route_local_backend)),
        ..CatalogContext::default()
    };
    catalog_context_key(host, provider_id, &context)
}

/// Which copy of a model a snapshot holds. A refresh or an amendment makes new copies, so a
/// late amendment based on an older copy can be refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ModelStamp(u64);

/// A published model list. Clones share it; [`CatalogSnapshot::same`] tells whether two
/// handles are the very same publication.
#[derive(Debug, Clone)]
pub struct CatalogSnapshot {
    result: Arc<ProviderModelDiscoveryResult>,
    stamps: Arc<[ModelStamp]>,
}

impl CatalogSnapshot {
    /// The model list.
    pub fn result(&self) -> &ProviderModelDiscoveryResult {
        &self.result
    }

    /// Whether `other` is this same publication, not merely an equal one.
    pub fn same(&self, other: &CatalogSnapshot) -> bool {
        Arc::ptr_eq(&self.result, &other.result)
    }

    /// The copy of the model at `index`.
    pub fn stamp(&self, index: usize) -> Option<ModelStamp> {
        self.stamps.get(index).copied()
    }

    /// The first model whose model id is `model_id`, with its copy.
    pub fn find_model(&self, model_id: &str) -> Option<(&ProviderModel, ModelStamp)> {
        let index = self
            .result
            .models
            .iter()
            .position(|model| model.model_id == model_id)?;
        Some((&self.result.models[index], self.stamps[index]))
    }

    fn with(&self, result: ProviderModelDiscoveryResult) -> CatalogSnapshot {
        CatalogSnapshot {
            result: Arc::new(result),
            stamps: Arc::clone(&self.stamps),
        }
    }
}

impl std::ops::Deref for CatalogSnapshot {
    type Target = ProviderModelDiscoveryResult;

    fn deref(&self) -> &ProviderModelDiscoveryResult {
        &self.result
    }
}

/// Resource counts for diagnostics; never connection identities or model data.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CatalogDiagnostics {
    /// Model lists kept.
    pub entries: usize,
    /// Refreshes in flight.
    pub pending: usize,
    /// Subscribed listeners.
    pub listeners: usize,
}

struct PendingInner {
    done: Latch,
    result: Mutex<Option<CatalogSnapshot>>,
}

/// A refresh in flight, shared by every caller that asked while it ran.
#[derive(Clone)]
struct Pending(Arc<PendingInner>);

impl Pending {
    fn new() -> Pending {
        Pending(Arc::new(PendingInner {
            done: Latch::new(),
            result: Mutex::new(None),
        }))
    }

    fn resolve(&self, snapshot: CatalogSnapshot) {
        *lock(&self.0.result) = Some(snapshot);
        self.0.done.set();
    }

    fn result(&self) -> Option<CatalogSnapshot> {
        lock(&self.0.result).clone()
    }
}

/// The answer to a refresh request: a list at once, or a refresh in flight to wait for.
#[derive(Clone)]
pub struct CatalogRefresh(RefreshState);

#[derive(Clone)]
enum RefreshState {
    Ready(CatalogSnapshot),
    Pending(Pending),
}

impl CatalogRefresh {
    /// Whether the answer is still being worked out.
    pub fn is_pending(&self) -> bool {
        match &self.0 {
            RefreshState::Ready(_) => false,
            RefreshState::Pending(pending) => !pending.0.done.is_set(),
        }
    }

    /// Whether both answers come from the same refresh in flight.
    pub fn shares_request_with(&self, other: &CatalogRefresh) -> bool {
        match (&self.0, &other.0) {
            (RefreshState::Pending(left), RefreshState::Pending(right)) => {
                Arc::ptr_eq(&left.0, &right.0)
            }
            _ => false,
        }
    }

    /// Blocks until the list is known. A refresh always settles: it succeeds, fails, is
    /// cancelled or times out.
    pub fn wait(&self) -> CatalogSnapshot {
        match &self.0 {
            RefreshState::Ready(snapshot) => snapshot.clone(),
            RefreshState::Pending(pending) => {
                pending.0.done.wait();
                pending.result().unwrap_or_else(missing_answer)
            }
        }
    }

    /// The list when it is known, waiting at most `limit`.
    pub fn wait_timeout(&self, limit: Duration) -> Option<CatalogSnapshot> {
        match &self.0 {
            RefreshState::Ready(snapshot) => Some(snapshot.clone()),
            RefreshState::Pending(pending) => {
                if pending.0.done.wait_timeout(limit) {
                    pending.result()
                } else {
                    None
                }
            }
        }
    }
}

/// What a settled refresh answers if its result were missing; a refresh always stores its
/// result before it settles, so this is never seen.
fn missing_answer() -> CatalogSnapshot {
    CatalogSnapshot {
        result: Arc::new(ProviderModelDiscoveryResult {
            complete: None,
            status: RouteReadiness::NotConfigured,
            provider_id: ProviderId::Local,
            backend_kind: crate::provider_runtime::types::ProviderBackendKind::Unavailable,
            models: Vec::new(),
            message: Some(FAILED_MESSAGE.to_string()),
            diagnostics: None,
            local_backend: None,
            freshness: Some(InventoryFreshness::Unverified),
            refresh_state: Some(ModelRefreshState::Failed),
            verified_at: None,
        }),
        stamps: Arc::from(Vec::new()),
    }
}

struct Entry {
    /// Which entry object this is: replaced entries never publish.
    serial: u64,
    key: String,
    generation: u64,
    snapshot: Option<CatalogSnapshot>,
    controller: Option<CancelToken>,
    pending: Option<Pending>,
    retry_at: Option<Millis>,
}

#[derive(Default)]
struct State {
    entries: IndexMap<String, Entry>,
    current: IndexMap<ProviderId, String>,
    next_serial: u64,
}

type Listener = Arc<Mutex<dyn FnMut(ProviderId, &CatalogSnapshot) + Send>>;

struct Shared {
    state: Mutex<State>,
    listeners: Mutex<IndexMap<u64, Listener>>,
    next_listener: AtomicU64,
    next_stamp: AtomicU64,
    clock: Arc<dyn Clock>,
    timeout: Duration,
}

fn lock<T: ?Sized>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// What ended a refresh's wait.
enum Outcome {
    Finished(Result<ProviderModelDiscoveryResult, String>),
    /// Cancelled, superseded or timed out.
    Aborted,
}

/// Where the provider's answer, a cancellation or the deadline meets the waiting refresh.
/// The first to arrive wins.
struct Slot {
    outcome: Mutex<Option<Outcome>>,
    changed: Condvar,
}

impl Slot {
    fn offer(&self, outcome: Outcome) {
        let mut slot = lock(&self.outcome);
        if slot.is_none() {
            *slot = Some(outcome);
            self.changed.notify_all();
        }
    }
}

/// The catalog: one owner for model list freshness and refresh order, shared by cloning.
#[derive(Clone)]
pub struct ModelCatalog {
    shared: Arc<Shared>,
}

impl std::fmt::Debug for ModelCatalog {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ModelCatalog")
            .field("diagnostics", &self.diagnostics())
            .finish()
    }
}

impl ModelCatalog {
    /// An empty catalog reading time from `clock`, abandoning refreshes after
    /// [`DEFAULT_REFRESH_TIMEOUT`].
    pub fn new(clock: Arc<dyn Clock>) -> ModelCatalog {
        ModelCatalog::with_timeout(clock, DEFAULT_REFRESH_TIMEOUT)
    }

    /// An empty catalog abandoning refreshes after `timeout`.
    pub fn with_timeout(clock: Arc<dyn Clock>, timeout: Duration) -> ModelCatalog {
        ModelCatalog {
            shared: Arc::new(Shared {
                state: Mutex::new(State::default()),
                listeners: Mutex::new(IndexMap::new()),
                next_listener: AtomicU64::new(0),
                next_stamp: AtomicU64::new(0),
                clock,
                timeout,
            }),
        }
    }

    fn fresh_stamps(&self, count: usize) -> Arc<[ModelStamp]> {
        (0..count)
            .map(|_| ModelStamp(self.shared.next_stamp.fetch_add(1, Ordering::Relaxed) + 1))
            .collect()
    }

    fn snapshot_of(&self, result: ProviderModelDiscoveryResult) -> CatalogSnapshot {
        let stamps = self.fresh_stamps(result.models.len());
        CatalogSnapshot {
            result: Arc::new(result),
            stamps,
        }
    }

    fn now(&self) -> Millis {
        self.shared.clock.now_ms()
    }

    /// Calls `listener` with every list published, from the thread that published it.
    /// Returns the id that unsubscribes it.
    pub fn subscribe(
        &self,
        listener: impl FnMut(ProviderId, &CatalogSnapshot) + Send + 'static,
    ) -> u64 {
        let id = self.shared.next_listener.fetch_add(1, Ordering::Relaxed) + 1;
        lock(&self.shared.listeners).insert(id, Arc::new(Mutex::new(listener)));
        id
    }

    /// Removes a listener; whether it was subscribed.
    pub fn unsubscribe(&self, id: u64) -> bool {
        lock(&self.shared.listeners).shift_remove(&id).is_some()
    }

    fn emit(&self, provider: ProviderId, snapshot: &CatalogSnapshot) {
        let listeners: Vec<Listener> = lock(&self.shared.listeners).values().cloned().collect();
        for listener in listeners {
            (lock(&listener))(provider, snapshot);
        }
    }

    /// Resource counts for diagnostics.
    pub fn diagnostics(&self) -> CatalogDiagnostics {
        let state = lock(&self.shared.state);
        CatalogDiagnostics {
            entries: state.entries.len(),
            pending: state
                .entries
                .values()
                .filter(|entry| entry.pending.is_some())
                .count(),
            listeners: lock(&self.shared.listeners).len(),
        }
    }

    /// Where `provider`'s list lives: Local lists per connection when the connection's
    /// identity is given, otherwise the provider's most recent list.
    fn entry_key(state: &State, provider: ProviderId, identity: Option<&str>) -> String {
        match identity {
            Some(identity) if provider == ProviderId::Local => {
                format!("{}:{identity}", provider.id())
            }
            _ => state
                .current
                .get(&provider)
                .cloned()
                .unwrap_or_else(|| provider.id().to_string()),
        }
    }

    /// The list published for `provider`, without asking the provider.
    pub fn get(&self, provider: ProviderId) -> Option<CatalogSnapshot> {
        let state = lock(&self.shared.state);
        let key = Self::entry_key(&state, provider, None);
        state.entries.get(&key)?.snapshot.clone()
    }

    /// The list published for `provider` only when it belongs to the connection `context`
    /// describes; routing decisions may use no other evidence.
    pub fn get_for_context(
        &self,
        provider: ProviderId,
        host: &Host,
        context: &CatalogContext,
    ) -> Option<CatalogSnapshot> {
        let identity = catalog_context_key(host, provider, context);
        let state = lock(&self.shared.state);
        let key = Self::entry_key(&state, provider, Some(&identity));
        let entry = state.entries.get(&key)?;
        (entry.key == identity)
            .then(|| entry.snapshot.clone())
            .flatten()
    }

    /// Replaces the first model with model id `id` in `provider`'s list by `amend(model)`
    /// and tells listeners. With `expected`, only when that model is still the copy the
    /// caller read, so late request evidence cannot change a model a refresh replaced.
    pub fn amend_model(
        &self,
        provider: ProviderId,
        id: &str,
        amend: impl FnOnce(&ProviderModel) -> ProviderModel,
        expected: Option<ModelStamp>,
    ) -> bool {
        let published = {
            let mut state = lock(&self.shared.state);
            let key = Self::entry_key(&state, provider, None);
            let Some(entry) = state.entries.get_mut(&key) else {
                return false;
            };
            let Some(snapshot) = entry.snapshot.as_ref() else {
                return false;
            };
            let Some(index) = snapshot
                .models
                .iter()
                .position(|model| model.model_id == id)
            else {
                return false;
            };
            if expected.is_some_and(|expected| snapshot.stamps[index] != expected) {
                return false;
            }
            let mut result = (*snapshot.result).clone();
            result.models[index] = amend(&snapshot.models[index]);
            let mut stamps = snapshot.stamps.to_vec();
            stamps[index] = self.fresh_stamps(1)[0];
            let next = CatalogSnapshot {
                result: Arc::new(result),
                stamps: Arc::from(stamps),
            };
            entry.snapshot = Some(next.clone());
            next
        };
        self.emit(provider, &published);
        true
    }

    /// Cancels `provider`'s refreshes and forgets its lists; late work cannot publish into
    /// a replacement.
    pub fn invalidate(&self, provider: ProviderId) {
        let mut state = lock(&self.shared.state);
        let prefix = format!("{}:", provider.id());
        state.entries.retain(|key, entry| {
            let matches = key == provider.id() || key.starts_with(&prefix);
            if matches && let Some(controller) = &entry.controller {
                controller.cancel();
            }
            !matches
        });
        state.current.shift_remove(&provider);
    }

    /// Stops `provider`'s refreshes in flight, except the one for the connection `except`
    /// describes, keeping every connection's list.
    pub fn cancel_pending(
        &self,
        provider: ProviderId,
        host: &Host,
        except: Option<&CatalogContext>,
    ) {
        let identity = except.map(|context| catalog_context_key(host, provider, context));
        let controllers: Vec<CancelToken> = {
            let state = lock(&self.shared.state);
            let retained = except.map(|_| Self::entry_key(&state, provider, identity.as_deref()));
            let prefix = format!("{}:", provider.id());
            state
                .entries
                .iter()
                .filter(|(key, _)| {
                    (key.as_str() == provider.id() || key.starts_with(&prefix))
                        && Some(key.as_str()) != retained.as_deref()
                })
                .filter_map(|(_, entry)| entry.controller.clone())
                .collect()
        };
        for controller in controllers {
            controller.cancel();
        }
    }

    /// Cancels every refresh and forgets every list. Listeners stay subscribed.
    pub fn dispose(&self) {
        let controllers: Vec<CancelToken> = {
            let mut state = lock(&self.shared.state);
            let controllers = state
                .entries
                .values()
                .filter_map(|entry| entry.controller.clone())
                .collect();
            state.entries.clear();
            state.current.clear();
            controllers
        };
        for controller in controllers {
            controller.cancel();
        }
    }

    /// [`start_refresh`](Self::start_refresh), waiting for the answer.
    pub fn refresh(
        &self,
        runtime: Arc<dyn ProviderRuntime>,
        host: &Host,
        context: &CatalogContext,
    ) -> CatalogSnapshot {
        self.start_refresh(runtime, host, context).wait()
    }

    /// Asks `runtime` for its models unless a fresh list or a pending retry window answers
    /// first. Requests for the same connection share one refresh and its cancel token; a
    /// connection change cancels the previous one. Only the newest refresh of the current
    /// connection publishes. A refresh that fails, is cancelled or times out answers with
    /// the previous models marked unverified.
    pub fn start_refresh(
        &self,
        runtime: Arc<dyn ProviderRuntime>,
        host: &Host,
        context: &CatalogContext,
    ) -> CatalogRefresh {
        let id = runtime.provider_id();
        let key = catalog_context_key(host, id, context);
        let storage_key = if id == ProviderId::Local {
            format!("{}:{key}", id.id())
        } else {
            id.id().to_string()
        };
        // A provider's listed models are read only when a refresh starts with nothing to show
        // yet, as in the reference. The provider may consult this catalog while listing, so
        // the catalog is unlocked for the call and the decision is then made afresh.
        let mut initial: Option<ProviderModelDiscoveryResult> = None;
        let mut changed_connection = false;
        let (mut state, controller, generation, previous) = loop {
            let mut state = lock(&self.shared.state);
            state.current.insert(id, storage_key.clone());
            let existing_key = state
                .entries
                .get(&storage_key)
                .map(|entry| entry.key.clone());
            changed_connection |= existing_key
                .as_ref()
                .is_some_and(|existing| *existing != key);
            if existing_key.as_deref() != Some(key.as_str()) {
                if let Some(controller) = state
                    .entries
                    .get(&storage_key)
                    .and_then(|entry| entry.controller.clone())
                {
                    controller.cancel();
                }
                state.next_serial += 1;
                let serial = state.next_serial;
                state.entries.insert(
                    storage_key.clone(),
                    Entry {
                        serial,
                        key: key.clone(),
                        generation: 0,
                        snapshot: None,
                        controller: None,
                        pending: None,
                        retry_at: None,
                    },
                );
            }
            let now = self.now();
            let Some(entry) = state.entries.get_mut(&storage_key) else {
                drop(state);
                let listed = initial.unwrap_or_else(|| runtime.discover_models());
                return CatalogRefresh(RefreshState::Ready(self.snapshot_of(listed)));
            };
            if let Some(pending) = &entry.pending {
                return CatalogRefresh(RefreshState::Pending(pending.clone()));
            }
            if !context.forced()
                && let Some(snapshot) = &entry.snapshot
                && entry.retry_at.unwrap_or(0.0) > now
            {
                return CatalogRefresh(RefreshState::Ready(snapshot.clone()));
            }
            let ttl = if id == ProviderId::Local {
                LOCAL_TTL_MS
            } else {
                REMOTE_TTL_MS
            };
            if !context.forced()
                && let Some(snapshot) = &entry.snapshot
                && snapshot.freshness == Some(InventoryFreshness::Verified)
                && now - snapshot.verified_at.unwrap_or(0.0) < ttl
            {
                return CatalogRefresh(RefreshState::Ready(snapshot.clone()));
            }
            let previous = match (&entry.snapshot, initial.take()) {
                (Some(snapshot), _) => snapshot.clone(),
                (None, Some(listed)) if changed_connection || id == ProviderId::Local => self
                    .snapshot_of(ProviderModelDiscoveryResult {
                        models: Vec::new(),
                        ..listed
                    }),
                (None, Some(listed)) => self.snapshot_of(listed),
                (None, None) => {
                    drop(state);
                    initial = Some(runtime.discover_models());
                    continue;
                }
            };
            let controller = CancelToken::new();
            entry.controller = Some(controller.clone());
            entry.generation += 1;
            let generation = entry.generation;
            break (state, controller, generation, previous);
        };
        let Some(entry) = state.entries.get_mut(&storage_key) else {
            return CatalogRefresh(RefreshState::Ready(previous));
        };
        let loading = previous.with(ProviderModelDiscoveryResult {
            freshness: Some(InventoryFreshness::Unverified),
            refresh_state: Some(ModelRefreshState::Loading),
            ..(*previous.result).clone()
        });
        entry.snapshot = Some(loading.clone());
        let pending = Pending::new();
        entry.pending = Some(pending.clone());
        let serial = entry.serial;
        drop(state);
        self.emit(id, &loading);

        // The caller's token cancels this refresh only while it runs: the link is taken back
        // off the caller's token when the refresh ends.
        let link = context.signal.as_ref().map(|signal| {
            let linked = controller.clone();
            CallerLink {
                signal: signal.clone(),
                id: signal.on_cancel(move || linked.cancel()),
            }
        });
        let options = RefreshModelsOptions {
            cwd: context.cwd.clone(),
            local_config: context.local_config.clone(),
            local_backend: context.local_backend,
            provider_config: context.provider_config.clone(),
            force_refresh: context.force_refresh,
        };
        let work = Arc::new(Mutex::new(Some(Work {
            catalog: self.clone(),
            runtime,
            options,
            controller,
            link,
            pending: pending.clone(),
            provider: id,
            storage_key,
            serial,
            generation,
            previous,
        })));
        let handed = Arc::clone(&work);
        let spawned = std::thread::Builder::new()
            .name("ubume-model-refresh".into())
            .spawn(move || {
                if let Some(work) = lock(&handed).take() {
                    work.run();
                }
            });
        if spawned.is_err() {
            // Without a thread of its own, the refresh runs on the caller's.
            if let Some(work) = lock(&work).take() {
                work.run();
            }
        }
        CatalogRefresh(RefreshState::Pending(pending))
    }
}

/// The caller's token cancelling a refresh, for as long as this value lives.
struct CallerLink {
    signal: CancelToken,
    id: CallbackId,
}

impl Drop for CallerLink {
    fn drop(&mut self) {
        self.signal.remove(self.id);
    }
}

/// One refresh running on its own thread.
struct Work {
    catalog: ModelCatalog,
    runtime: Arc<dyn ProviderRuntime>,
    options: RefreshModelsOptions,
    controller: CancelToken,
    /// Holding this keeps the caller's token linked to the controller.
    link: Option<CallerLink>,
    pending: Pending,
    provider: ProviderId,
    storage_key: String,
    serial: u64,
    generation: u64,
    previous: CatalogSnapshot,
}

/// `Number(value)` for a diagnostics value.
fn diagnostic_number(value: Option<&DiagnosticValue>) -> f64 {
    match value {
        None => f64::NAN,
        Some(DiagnosticValue::Null) => 0.0,
        Some(DiagnosticValue::Bool(flag)) => f64::from(u8::from(*flag)),
        Some(DiagnosticValue::Number(number)) => *number,
        Some(DiagnosticValue::Text(text)) => js_string_to_number(text),
    }
}

impl Work {
    fn run(self) {
        let outcome = self.wait_for_outcome();
        let catalog = &self.catalog;
        // `Some(None)` clears the retry time, `Some(Some(at))` sets it.
        let retry_at: Option<Option<Millis>>;
        let snapshot = match outcome {
            Outcome::Finished(Ok(result)) => {
                let failed = (!result.models.is_empty()
                    && result
                        .models
                        .iter()
                        .all(|model| model.source == Some(ProviderModelSource::Fallback)))
                    || result.status != RouteReadiness::Ready
                    || result.freshness == Some(InventoryFreshness::Unverified)
                    || result
                        .diagnostics
                        .as_ref()
                        .and_then(|diagnostics| diagnostics.get("refreshFailed"))
                        == Some(&DiagnosticValue::Bool(true));
                if failed {
                    let retry = diagnostic_number(
                        result
                            .diagnostics
                            .as_ref()
                            .and_then(|diagnostics| diagnostics.get("retryAfterMs")),
                    );
                    let keep_previous = !self.previous.models.is_empty();
                    let snapshot = ProviderModelDiscoveryResult {
                        models: if keep_previous {
                            self.previous.models.clone()
                        } else {
                            result.models.clone()
                        },
                        freshness: Some(InventoryFreshness::Unverified),
                        refresh_state: Some(
                            result.refresh_state.unwrap_or(ModelRefreshState::Failed),
                        ),
                        verified_at: self.previous.verified_at,
                        ..result
                    };
                    let snapshot = if keep_previous {
                        self.previous.with(snapshot)
                    } else {
                        catalog.snapshot_of(snapshot)
                    };
                    let wait = if retry.is_nan() || retry == 0.0 {
                        DEFAULT_RETRY_MS
                    } else {
                        retry
                    };
                    retry_at = Some(Some(catalog.now() + wait));
                    snapshot
                } else {
                    let verified_at = catalog.now();
                    let mut unique: IndexMap<String, ProviderModel> = IndexMap::new();
                    for model in &result.models {
                        let mut model = model.clone();
                        model.provider_id = Some(self.provider);
                        model.verified_at = Some(catalog.now());
                        unique.insert(model.model_id.clone(), model);
                    }
                    let refresh_state = if result.models.is_empty() {
                        ModelRefreshState::Empty
                    } else {
                        ModelRefreshState::Refreshed
                    };
                    retry_at = Some(None);
                    catalog.snapshot_of(ProviderModelDiscoveryResult {
                        freshness: Some(InventoryFreshness::Verified),
                        refresh_state: Some(refresh_state),
                        verified_at: Some(verified_at),
                        models: unique.into_values().collect(),
                        ..result
                    })
                }
            }
            Outcome::Finished(Err(_)) | Outcome::Aborted => {
                let message = if self.controller.is_cancelled() {
                    CANCELED_MESSAGE
                } else {
                    FAILED_MESSAGE
                };
                let snapshot = self.previous.with(ProviderModelDiscoveryResult {
                    freshness: Some(InventoryFreshness::Unverified),
                    refresh_state: Some(ModelRefreshState::Failed),
                    message: Some(message.to_string()),
                    ..(*self.previous.result).clone()
                });
                retry_at = Some(Some(catalog.now() + DEFAULT_RETRY_MS));
                snapshot
            }
        };
        let published = {
            let mut state = lock(&catalog.shared.state);
            match state.entries.get_mut(&self.storage_key) {
                Some(entry)
                    if entry.serial == self.serial && entry.generation == self.generation =>
                {
                    entry.snapshot = Some(snapshot.clone());
                    if let Some(retry_at) = retry_at {
                        entry.retry_at = retry_at;
                    }
                    entry.pending = None;
                    entry.controller = None;
                    true
                }
                _ => false,
            }
        };
        drop(self.link);
        if published {
            catalog.emit(self.provider, &snapshot);
        }
        self.pending.resolve(snapshot);
    }

    /// Runs the provider on another thread and waits for its answer, a cancellation or the
    /// time limit, whichever comes first.
    fn wait_for_outcome(&self) -> Outcome {
        let slot = Arc::new(Slot {
            outcome: Mutex::new(None),
            changed: Condvar::new(),
        });
        {
            let answer_slot = Arc::clone(&slot);
            let runtime = Arc::clone(&self.runtime);
            let options = self.options.clone();
            let controller = self.controller.clone();
            let spawned = std::thread::Builder::new()
                .name("ubume-model-provider".into())
                .spawn(move || {
                    let answer = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        runtime
                            .refresh_models(&options, &controller)
                            .unwrap_or_else(|| Ok(runtime.discover_models()))
                    }))
                    .unwrap_or_else(|_| Err("Model discovery failed.".to_string()));
                    answer_slot.offer(Outcome::Finished(answer));
                });
            if spawned.is_err() {
                slot.offer(Outcome::Finished(
                    Err("Model discovery failed.".to_string()),
                ));
            }
        }
        {
            let slot = Arc::clone(&slot);
            self.controller
                .on_cancel(move || slot.offer(Outcome::Aborted));
        }
        let deadline = Instant::now() + self.catalog.shared.timeout;
        let mut outcome = lock(&slot.outcome);
        loop {
            if let Some(found) = outcome.take() {
                return found;
            }
            let now = Instant::now();
            if now >= deadline {
                drop(outcome);
                slot.offer(Outcome::Aborted);
                self.controller.cancel();
                return lock(&slot.outcome).take().unwrap_or(Outcome::Aborted);
            }
            outcome = slot
                .changed
                .wait_timeout(outcome, deadline - now)
                .map(|(guard, _)| guard)
                .unwrap_or_else(|poisoned| poisoned.into_inner().0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::env::{Env, Platform};

    fn host(platform: Platform, pairs: &[(&str, &str)], home: &str) -> Host {
        Host::new(
            platform,
            Env::from_pairs(platform, pairs.iter().copied()),
            home,
            "/work",
        )
    }

    #[test]
    fn identity_files_follow_each_platforms_paths() {
        let mac = host(Platform::Darwin, &[], "/Users/me");
        assert_eq!(
            identity_files(&mac, ProviderId::Anthropic, "/work"),
            [
                "/Users/me/.claude/.credentials.json",
                "/Users/me/.claude/settings.json",
                "/work/.claude/settings.json",
                "/work/.claude/settings.local.json",
                "/Library/Application Support/ClaudeCode/managed-settings.json",
            ]
        );
        let linux = host(Platform::Linux, &[("CLAUDE_CONFIG_DIR", "")], "/home/me");
        assert_eq!(
            identity_files(&linux, ProviderId::Anthropic, "/work")[4],
            "/etc/claude-code/managed-settings.json"
        );
        assert_eq!(
            identity_files(&linux, ProviderId::Anthropic, "/work")[0],
            "/home/me/.claude/.credentials.json",
            "an empty CLAUDE_CONFIG_DIR falls back"
        );
        let windows = host(
            Platform::Win32,
            &[("programfiles", "D:\\Apps"), ("VIBE_HOME", "E:\\vibe")],
            "C:\\Users\\me",
        );
        assert_eq!(
            identity_files(&windows, ProviderId::Anthropic, "C:\\work")[4],
            "D:\\Apps\\ClaudeCode\\managed-settings.json"
        );
        assert_eq!(
            identity_files(&windows, ProviderId::Mistral, "C:\\work"),
            [
                "E:\\vibe\\config.toml",
                "E:\\vibe\\.env",
                "C:\\work\\.vibe\\config.toml",
                "C:\\work\\.vibe\\.env",
            ]
        );
        let bare_windows = host(Platform::Win32, &[], "C:\\Users\\me");
        assert_eq!(
            identity_files(&bare_windows, ProviderId::Anthropic, "C:\\work")[4],
            "C:\\Program Files\\ClaudeCode\\managed-settings.json"
        );
        assert_eq!(
            identity_files(&bare_windows, ProviderId::Google, "C:\\work"),
            ["C:\\Users\\me\\.gemini\\antigravity-cli\\settings.json"]
        );
        assert_eq!(
            identity_files(&bare_windows, ProviderId::Openai, "C:\\work"),
            ["C:\\Users\\me\\.codex\\auth.json"]
        );
        assert!(identity_files(&mac, ProviderId::Local, "/work").is_empty());
        assert!(identity_files(&mac, ProviderId::CodexaNative, "/work").is_empty());
    }

    #[test]
    fn diagnostic_numbers_read_as_javascripts_number_does() {
        assert!(diagnostic_number(None).is_nan());
        assert_eq!(diagnostic_number(Some(&DiagnosticValue::Null)), 0.0);
        assert_eq!(diagnostic_number(Some(&DiagnosticValue::Bool(true))), 1.0);
        assert_eq!(
            diagnostic_number(Some(&DiagnosticValue::Number(-3.0))),
            -3.0
        );
        assert_eq!(
            diagnostic_number(Some(&DiagnosticValue::Text(" 0x10 ".into()))),
            16.0
        );
        assert!(diagnostic_number(Some(&DiagnosticValue::Text("soon".into()))).is_nan());
    }
}
