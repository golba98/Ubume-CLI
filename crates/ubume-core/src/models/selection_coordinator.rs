//! Who owns the model selection in progress, and what this session has learned about each
//! model on each connection.
//!
//! Navigation ownership (which picker is in front) and selection generations (which attempt
//! is current) are separate counters: moving between pickers does not cancel a request whose
//! evidence is still wanted. Validation and rejection evidence is keyed by connection and
//! model, and each pair carries a revision so an outcome from a superseded attempt is ignored.
//! Provider health and saved preferences are not kept here.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};

use indexmap::IndexMap;

use crate::cancel::CancelToken;
use crate::clock::{Clock, Millis};
use crate::provider_launcher::types::{LocalBackendId, ProviderId, ProviderWorkspaceOverride};
use crate::provider_runtime::failures::{ProviderFailure, is_model_failure};
use crate::provider_runtime::types::{
    ProviderBackendKind, ProviderModelDiscoveryResult, ProviderRoute, ProviderRouteValidationResult,
};

/// Where a local server selection stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocalSelectionPhase {
    /// The server is being reached and its loaded models listed.
    Checking,
    /// The server answered; the user is choosing a model.
    Picking,
    /// The server could not be used.
    Failed,
    /// A model was chosen and is being checked.
    Validating,
}

impl LocalSelectionPhase {
    /// The name the reference uses for this phase.
    pub const fn id(self) -> &'static str {
        match self {
            LocalSelectionPhase::Checking => "checking",
            LocalSelectionPhase::Picking => "picking",
            LocalSelectionPhase::Failed => "failed",
            LocalSelectionPhase::Validating => "validating",
        }
    }
}

/// What a local server selection has gathered so far. The configuration is the one the user
/// was editing when the selection began, kept apart from the saved one.
#[derive(Debug, Clone, PartialEq)]
pub struct LocalSelection {
    /// The local settings being edited, copied when the selection began.
    pub config: ProviderWorkspaceOverride,
    /// The server's loaded models, once listed.
    pub discovery: Option<ProviderModelDiscoveryResult>,
    /// The check of the chosen model, once made.
    pub validation: Option<ProviderRouteValidationResult>,
    /// When the server was last checked.
    pub checked_at: Option<Millis>,
    /// Where the selection stands.
    pub phase: LocalSelectionPhase,
    /// A message shown in the picker while the selection is open.
    pub message: Option<String>,
    /// Whether a failure may be retried.
    pub retryable: Option<bool>,
}

/// Changes to a local selection. A field left `None` is kept; `Some(None)` clears it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LocalSelectionChanges {
    /// A new copy of the settings being edited.
    pub config: Option<ProviderWorkspaceOverride>,
    /// The server's loaded models.
    pub discovery: Option<Option<ProviderModelDiscoveryResult>>,
    /// The check of the chosen model.
    pub validation: Option<Option<ProviderRouteValidationResult>>,
    /// When the server was checked.
    pub checked_at: Option<Option<Millis>>,
    /// Where the selection now stands.
    pub phase: Option<LocalSelectionPhase>,
    /// The message shown in the picker.
    pub message: Option<Option<String>>,
    /// Whether a failure may be retried.
    pub retryable: Option<Option<bool>>,
}

impl LocalSelectionChanges {
    /// Changes that only move the selection to `phase`.
    pub fn phase(phase: LocalSelectionPhase) -> LocalSelectionChanges {
        LocalSelectionChanges {
            phase: Some(phase),
            ..LocalSelectionChanges::default()
        }
    }

    fn apply(self, local: &mut LocalSelection) {
        if let Some(config) = self.config {
            local.config = config;
        }
        if let Some(discovery) = self.discovery {
            local.discovery = discovery;
        }
        if let Some(validation) = self.validation {
            local.validation = validation;
        }
        if let Some(checked_at) = self.checked_at {
            local.checked_at = checked_at;
        }
        if let Some(phase) = self.phase {
            local.phase = phase;
        }
        if let Some(message) = self.message {
            local.message = message;
        }
        if let Some(retryable) = self.retryable {
            local.retryable = retryable;
        }
    }
}

/// The parts of a selection attempt that change while it runs.
#[derive(Debug, Clone, PartialEq)]
pub struct TransitionState {
    /// The route being selected; a local selection gets its model when one is bound.
    pub route: ProviderRoute,
    /// How many times a local model was bound to this attempt; `None` before the first.
    pub model_generation: Option<u64>,
    /// Present for a local server selection.
    pub local: Option<LocalSelection>,
}

struct TransitionInner {
    id: u64,
    navigation: u64,
    connection: String,
    signal: CancelToken,
    state: Mutex<TransitionState>,
}

/// One selection attempt. Clones share the attempt, so the caller and the coordinator's
/// `candidate` see the same route and local progress.
#[derive(Clone)]
pub struct SelectionTransition {
    inner: Arc<TransitionInner>,
}

impl SelectionTransition {
    /// The attempt's generation number.
    pub fn id(&self) -> u64 {
        self.inner.id
    }

    /// The navigation token when the attempt began.
    pub fn navigation(&self) -> u64 {
        self.inner.navigation
    }

    /// The connection identity the attempt's evidence belongs to.
    pub fn connection(&self) -> &str {
        &self.inner.connection
    }

    /// Cancelled when a newer attempt or a cancel supersedes this one.
    pub fn signal(&self) -> &CancelToken {
        &self.inner.signal
    }

    fn lock(&self) -> MutexGuard<'_, TransitionState> {
        self.inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// The route being selected.
    pub fn route(&self) -> ProviderRoute {
        self.lock().route.clone()
    }

    /// How many local models were bound so far.
    pub fn model_generation(&self) -> Option<u64> {
        self.lock().model_generation
    }

    /// The local server progress, for a local selection.
    pub fn local(&self) -> Option<LocalSelection> {
        self.lock().local.clone()
    }

    /// Everything that changes while the attempt runs.
    pub fn state(&self) -> TransitionState {
        self.lock().clone()
    }

    /// Whether `other` is this same attempt.
    pub fn ptr_eq(&self, other: &SelectionTransition) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner)
    }
}

impl std::fmt::Debug for SelectionTransition {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SelectionTransition")
            .field("id", &self.inner.id)
            .field("navigation", &self.inner.navigation)
            .field("connection", &self.inner.connection)
            .field("aborted", &self.inner.signal.is_cancelled())
            .field("state", &*self.lock())
            .finish()
    }
}

crate::string_enum! {
    /// What this session knows about a model on one connection.
    pub enum SelectedModelStatus {
        /// Chosen, but no request has succeeded yet.
        Provisional = "provisional",
        /// A request on this model succeeded.
        Validated = "validated",
        /// The provider rejected the model.
        Unavailable = "unavailable",
    }
}

/// Session-only evidence about one model on one connection.
#[derive(Debug, Clone, PartialEq)]
pub struct SelectedModelState {
    /// What is known about the model.
    pub status: SelectedModelStatus,
    /// The failure that made the model unavailable.
    pub failure: Option<ProviderFailure>,
}

/// The local route last committed, with the configuration it was committed with.
#[derive(Debug, Clone, PartialEq)]
pub struct CommittedLocal {
    /// The committed route.
    pub route: ProviderRoute,
    /// The connection identity the route was committed on.
    pub connection: String,
    /// The local settings the selection was made with.
    pub config: ProviderWorkspaceOverride,
}

type Listener = Box<dyn FnMut() + Send>;
type EvidenceKey = (String, String);

/// Orders model selections within a session and keeps per-connection model evidence,
/// independently of provider health.
pub struct SelectionCoordinator {
    clock: Arc<dyn Clock>,
    generation: u64,
    navigation: u64,
    controller: Option<CancelToken>,
    models: HashMap<EvidenceKey, SelectedModelState>,
    revisions: HashMap<EvidenceKey, u64>,
    retry_at: HashMap<EvidenceKey, Millis>,
    listeners: IndexMap<u64, Listener>,
    next_listener: u64,
    version: u64,
    /// The provider the user is selecting in.
    pub selected_provider_id: Option<ProviderId>,
    /// The attempt in progress, if any.
    pub candidate: Option<SelectionTransition>,
    /// The local route last committed, if the last commit was a local one.
    pub committed_local: Option<CommittedLocal>,
    /// The route of the last request that succeeded.
    pub last_validated_route: Option<ProviderRoute>,
    /// Whether the user has chosen a model in this session.
    pub interactive_selection: bool,
}

impl std::fmt::Debug for SelectionCoordinator {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SelectionCoordinator")
            .field("generation", &self.generation)
            .field("navigation", &self.navigation)
            .field("version", &self.version)
            .field("selected_provider_id", &self.selected_provider_id)
            .field("candidate", &self.candidate)
            .finish_non_exhaustive()
    }
}

fn key(connection: &str, model: &str) -> EvidenceKey {
    (connection.to_string(), model.to_string())
}

impl SelectionCoordinator {
    /// An empty coordinator reading time from `clock`.
    pub fn new(clock: Arc<dyn Clock>) -> SelectionCoordinator {
        SelectionCoordinator {
            clock,
            generation: 0,
            navigation: 0,
            controller: None,
            models: HashMap::new(),
            revisions: HashMap::new(),
            retry_at: HashMap::new(),
            listeners: IndexMap::new(),
            next_listener: 0,
            version: 0,
            selected_provider_id: None,
            candidate: None,
            committed_local: None,
            last_validated_route: None,
            interactive_selection: false,
        }
    }

    /// Calls `listener` after every evidence change. Returns the id that unsubscribes it.
    pub fn subscribe(&mut self, listener: impl FnMut() + Send + 'static) -> u64 {
        self.next_listener += 1;
        self.listeners
            .insert(self.next_listener, Box::new(listener));
        self.next_listener
    }

    /// Removes a listener; whether it was subscribed.
    pub fn unsubscribe(&mut self, id: u64) -> bool {
        self.listeners.shift_remove(&id).is_some()
    }

    /// A number that changes whenever the evidence does, for consumers that redraw on change.
    pub fn snapshot(&self) -> u64 {
        self.version
    }

    fn emit(&mut self) {
        self.version += 1;
        for listener in self.listeners.values_mut() {
            listener();
        }
    }

    /// The current navigation token.
    pub fn navigation_token(&self) -> u64 {
        self.navigation
    }

    /// Moves navigation ownership on (and records the provider now selected) without
    /// cancelling evidence already being gathered.
    pub fn navigate(&mut self, provider_id: Option<ProviderId>) {
        self.navigation += 1;
        if let Some(provider_id) = provider_id {
            self.selected_provider_id = Some(provider_id);
        }
    }

    /// Starts a selection attempt for `route`, superseding the previous one, and advances the
    /// revision of this connection and model.
    pub fn begin(&mut self, route: ProviderRoute, connection: &str) -> SelectionTransition {
        self.begin_with(route, connection, None)
    }

    fn begin_with(
        &mut self,
        route: ProviderRoute,
        connection: &str,
        local: Option<LocalSelection>,
    ) -> SelectionTransition {
        if let Some(controller) = &self.controller {
            controller.cancel();
        }
        let signal = CancelToken::new();
        self.controller = Some(signal.clone());
        self.generation += 1;
        let model_id = route.model_id.clone();
        let provider_id = route.provider_id;
        let transition = SelectionTransition {
            inner: Arc::new(TransitionInner {
                id: self.generation,
                navigation: self.navigation,
                connection: connection.to_string(),
                signal,
                state: Mutex::new(TransitionState {
                    route,
                    model_generation: None,
                    local,
                }),
            }),
        };
        self.selected_provider_id = Some(provider_id);
        self.candidate = Some(transition.clone());
        let revision = self.revision(connection, &model_id) + 1;
        self.revisions.insert(key(connection, &model_id), revision);
        transition
    }

    /// Starts a local server selection. The chosen server and the configuration being edited
    /// are captured before the first request, apart from the active route.
    pub fn begin_local(
        &mut self,
        backend: LocalBackendId,
        connection: &str,
        config: &ProviderWorkspaceOverride,
    ) -> SelectionTransition {
        let route = ProviderRoute {
            provider_id: ProviderId::Local,
            model_id: String::new(),
            backend_kind: ProviderBackendKind::LocalOpenaiCompatible,
            reasoning: None,
            local_backend: Some(backend),
        };
        let local = LocalSelection {
            config: config.clone(),
            discovery: None,
            validation: None,
            checked_at: None,
            phase: LocalSelectionPhase::Checking,
            message: None,
            retryable: None,
        };
        let transition = self.begin_with(route, connection, Some(local));
        self.emit();
        transition
    }

    /// Applies `changes` to a current local selection; does nothing for a superseded one.
    pub fn update_local(
        &mut self,
        transition: &SelectionTransition,
        changes: LocalSelectionChanges,
    ) {
        if !self.is_current(transition) {
            return;
        }
        {
            let mut state = transition.lock();
            let Some(local) = state.local.as_mut() else {
                return;
            };
            changes.apply(local);
        }
        self.emit();
    }

    /// Binds the model chosen on a local server to a current attempt and moves it to
    /// validation.
    pub fn bind_local_model(&mut self, transition: &SelectionTransition, route: ProviderRoute) {
        if !self.is_current(transition) {
            return;
        }
        let model_id = route.model_id.clone();
        {
            let mut state = transition.lock();
            state.route = route;
            state.model_generation = Some(state.model_generation.unwrap_or(0) + 1);
        }
        let connection = transition.connection().to_string();
        let revision = self.revision(&connection, &model_id) + 1;
        self.revisions.insert(key(&connection, &model_id), revision);
        self.update_local(
            transition,
            LocalSelectionChanges::phase(LocalSelectionPhase::Validating),
        );
    }

    /// Whether `transition` is still the current attempt and was not cancelled, whatever the
    /// navigation did since.
    pub fn is_current(&self, transition: &SelectionTransition) -> bool {
        transition.id() == self.generation && !transition.signal().is_cancelled()
    }

    /// Whether `transition` is current and still owns the picker it was started from.
    pub fn owns_navigation(&self, transition: &SelectionTransition) -> bool {
        self.is_current(transition) && transition.navigation() == self.navigation
    }

    /// Clears the candidate when the finishing attempt is still current.
    pub fn finish(&mut self, transition: &SelectionTransition) {
        if self.is_current(transition) {
            self.candidate = None;
            self.emit();
        }
    }

    /// Records the current attempt's model as provisionally selected; a successful request
    /// validates it later. Returns false for a superseded attempt.
    pub fn commit(&mut self, transition: &SelectionTransition) -> bool {
        if !self.is_current(transition) {
            return false;
        }
        let state = transition.state();
        self.committed_local = state.local.as_ref().map(|local| CommittedLocal {
            route: state.route.clone(),
            connection: transition.connection().to_string(),
            config: local.config.clone(),
        });
        self.models.insert(
            key(transition.connection(), &state.route.model_id),
            SelectedModelState {
                status: SelectedModelStatus::Provisional,
                failure: None,
            },
        );
        self.interactive_selection = true;
        self.emit();
        true
    }

    /// The session's evidence about `model` on `connection`.
    pub fn state(&self, connection: &str, model: &str) -> Option<&SelectedModelState> {
        self.models.get(&key(connection, model))
    }

    /// The revision of `model` on `connection`, used to ignore outcomes of superseded
    /// attempts.
    pub fn revision(&self, connection: &str, model: &str) -> u64 {
        self.revisions
            .get(&key(connection, model))
            .copied()
            .unwrap_or(0)
    }

    /// How long to wait before retrying `model` on `connection`, in milliseconds from `now`;
    /// never negative.
    pub fn retry_delay(&self, connection: &str, model: &str, now: Millis) -> Millis {
        let at = self
            .retry_at
            .get(&key(connection, model))
            .copied()
            .unwrap_or(0.0);
        (at - now).max(0.0)
    }

    /// [`retry_delay`](Self::retry_delay) from the coordinator's clock.
    pub fn retry_delay_now(&self, connection: &str, model: &str) -> Millis {
        self.retry_delay(connection, model, self.clock.now_ms())
    }

    /// Records a failure of `model` on `connection` for the given revision (the current one
    /// when `None`). A retry delay is always remembered; only a model failure marks the model
    /// unavailable, so sign-in, network and quota failures never count against it.
    pub fn reject(
        &mut self,
        connection: &str,
        model: &str,
        failure: ProviderFailure,
        revision: Option<u64>,
    ) {
        let current = self.revision(connection, model);
        if revision.unwrap_or(current) != current {
            return;
        }
        if let Some(retry_after) = failure.retry_after_ms
            && retry_after > 0.0
        {
            self.retry_at
                .insert(key(connection, model), self.clock.now_ms() + retry_after);
        }
        if !is_model_failure(&failure) {
            return;
        }
        self.models.insert(
            key(connection, model),
            SelectedModelState {
                status: SelectedModelStatus::Unavailable,
                failure: Some(failure),
            },
        );
        self.emit();
    }

    /// Marks the route's model validated for the given revision (the current one when
    /// `None`) and remembers the route as the last that worked.
    pub fn validate(&mut self, connection: &str, route: &ProviderRoute, revision: Option<u64>) {
        let current = self.revision(connection, &route.model_id);
        if revision.unwrap_or(current) != current {
            return;
        }
        self.models.insert(
            key(connection, &route.model_id),
            SelectedModelState {
                status: SelectedModelStatus::Validated,
                failure: None,
            },
        );
        self.last_validated_route = Some(route.clone());
        self.emit();
    }

    /// Cancels and supersedes the candidate, keeping model evidence and saved preferences.
    pub fn cancel(&mut self) {
        if let Some(controller) = &self.controller {
            controller.cancel();
        }
        self.generation += 1;
        self.candidate = None;
        self.emit();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::ManualClock;
    use crate::provider_runtime::failures::classify_provider_failure;

    fn coordinator() -> SelectionCoordinator {
        SelectionCoordinator::new(Arc::new(ManualClock::new(1_000.0)))
    }

    fn route(provider_id: ProviderId, model: &str, backend: ProviderBackendKind) -> ProviderRoute {
        ProviderRoute {
            provider_id,
            model_id: model.to_string(),
            backend_kind: backend,
            reasoning: None,
            local_backend: None,
        }
    }

    #[test]
    fn model_failures_are_scoped_and_transient_failures_never_reject_the_model() {
        for (provider_id, backend) in [
            (ProviderId::Openai, ProviderBackendKind::CodexCliAuth),
            (ProviderId::Anthropic, ProviderBackendKind::ClaudeCodeAuth),
            (ProviderId::Google, ProviderBackendKind::AntigravityCliAuth),
            (ProviderId::Mistral, ProviderBackendKind::MistralVibeCliAuth),
            (
                ProviderId::Local,
                ProviderBackendKind::LocalOpenaiCompatible,
            ),
        ] {
            let mut state = coordinator();
            let withdrawn = route(provider_id, "withdrawn", backend);
            let transition = state.begin(withdrawn.clone(), "account-a");
            state.commit(&transition);
            for message in [
                "Authentication expired",
                "HTTP 429",
                "Quota exhausted",
                "ECONNRESET",
                "HTTP 503",
            ] {
                state.reject(
                    "account-a",
                    "withdrawn",
                    classify_provider_failure(message, None),
                    None,
                );
            }
            assert_eq!(
                state.state("account-a", "withdrawn").map(|s| s.status),
                Some(SelectedModelStatus::Provisional)
            );
            state.reject(
                "account-a",
                "withdrawn",
                classify_provider_failure("Model withdrawn is unavailable", None),
                None,
            );
            assert_eq!(
                state.state("account-a", "withdrawn").map(|s| s.status),
                Some(SelectedModelStatus::Unavailable)
            );
            assert!(state.state("account-b", "withdrawn").is_none());
            assert!(state.state("account-a", "working").is_none());
            let valid = route(provider_id, "working", backend);
            let next = state.begin(valid.clone(), "account-a");
            state.commit(&next);
            state.validate("account-a", &valid, None);
            assert_eq!(state.last_validated_route.as_ref(), Some(&valid));
            assert_eq!(
                state.state("account-a", "working").map(|s| s.status),
                Some(SelectedModelStatus::Validated)
            );
            assert_eq!(
                state.state("account-a", "withdrawn").map(|s| s.status),
                Some(SelectedModelStatus::Unavailable)
            );
        }
    }

    #[test]
    fn old_request_failures_cannot_invalidate_a_reselected_model() {
        let mut state = coordinator();
        let x = route(
            ProviderId::Google,
            "x",
            ProviderBackendKind::AntigravityCliAuth,
        );
        let old = state.begin(x.clone(), "connection");
        state.commit(&old);
        let revision = state.revision("connection", "x");
        let next = state.begin(x.clone(), "connection");
        state.commit(&next);
        state.validate("connection", &x, None);
        state.reject(
            "connection",
            "x",
            classify_provider_failure("Model x is unavailable", None),
            Some(revision),
        );
        assert!(old.signal().is_cancelled());
        assert!(!state.commit(&old));
        assert_eq!(
            state.state("connection", "x").map(|s| s.status),
            Some(SelectedModelStatus::Validated)
        );
    }

    #[test]
    fn navigation_and_cancellation_prevent_stale_focus_and_route_commits() {
        let mut state = coordinator();
        let transition = state.begin(
            route(
                ProviderId::Google,
                "x",
                ProviderBackendKind::AntigravityCliAuth,
            ),
            "connection",
        );
        state.navigate(Some(ProviderId::Openai));
        assert!(!state.owns_navigation(&transition));
        state.cancel();
        assert!(!state.is_current(&transition));
        assert!(!state.commit(&transition));
        assert_eq!(state.selected_provider_id, Some(ProviderId::Openai));
    }

    #[test]
    fn retry_delays_count_down_from_the_clock_and_never_go_negative() {
        let clock = ManualClock::new(10_000.0);
        let mut state = SelectionCoordinator::new(Arc::new(clock.clone()));
        let mut failure = classify_provider_failure("HTTP 429", None);
        failure.retry_after_ms = Some(3_000.0);
        state.reject("c", "m", failure, None);
        assert_eq!(state.retry_delay_now("c", "m"), 3_000.0);
        clock.advance(std::time::Duration::from_secs(5));
        assert_eq!(state.retry_delay_now("c", "m"), 0.0);
        assert_eq!(state.state("c", "m"), None);
    }

    #[test]
    fn listeners_hear_every_change_until_they_unsubscribe() {
        let heard = Arc::new(Mutex::new(0));
        let mut state = coordinator();
        let counter = Arc::clone(&heard);
        let id = state.subscribe(move || *counter.lock().unwrap() += 1);
        let local = state.begin_local(
            LocalBackendId::Unsloth,
            "local-connection",
            &ProviderWorkspaceOverride::default(),
        );
        state.update_local(
            &local,
            LocalSelectionChanges {
                message: Some(Some("Loading".into())),
                ..LocalSelectionChanges::default()
            },
        );
        assert_eq!(
            state
                .candidate
                .as_ref()
                .and_then(|c| c.local())
                .and_then(|l| l.message),
            Some("Loading".into())
        );
        let mut bound = local.route();
        bound.model_id = "qwen".into();
        state.bind_local_model(&local, bound);
        assert_eq!(local.model_generation(), Some(1));
        assert_eq!(
            local.local().map(|l| l.phase),
            Some(LocalSelectionPhase::Validating)
        );
        assert_eq!(state.revision("local-connection", "qwen"), 1);
        assert_eq!(*heard.lock().unwrap(), 3);
        assert_eq!(state.snapshot(), 3);
        assert!(state.unsubscribe(id));
        state.cancel();
        assert_eq!(*heard.lock().unwrap(), 3);
        assert_eq!(state.snapshot(), 4);
    }
}
