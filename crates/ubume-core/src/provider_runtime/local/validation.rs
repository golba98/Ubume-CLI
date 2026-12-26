//! Validations shared between callers: startup, refreshes and route selection that ask about
//! the same connection at once share one check, each caller can stop waiting on its own,
//! and a ready result stays fresh for a few seconds.

use std::sync::{Arc, Mutex};
use std::thread;

use super::check::{self, CheckOutcome};
use super::{ABORTED, FRESH_MS, LocalCheckOptions, Shared, ValidationWork, lock};
use crate::cancel::CancelToken;
use crate::latch::Latch;
use crate::provider_launcher::types::{LocalBackendId, ProviderId};
use crate::provider_runtime::types::{
    ProviderBackendKind, ProviderRouteValidationResult, RouteReadiness,
};

/// What a shared validation answers before its check has finished.
fn placeholder() -> ProviderRouteValidationResult {
    ProviderRouteValidationResult {
        discovery: None,
        failure: None,
        status: RouteReadiness::NotConfigured,
        provider_id: ProviderId::Local,
        backend_kind: ProviderBackendKind::Unavailable,
        message: None,
        diagnostics: None,
    }
}

/// See [`super::LocalRuntime::validate_local_provider`].
pub(super) fn validate_local_provider(
    shared: &Arc<Shared>,
    options: &LocalCheckOptions,
    force: bool,
    cancel: Option<&CancelToken>,
) -> Result<ProviderRouteValidationResult, String> {
    if cancel.is_some_and(CancelToken::is_cancelled) {
        return Err(ABORTED.to_string());
    }
    let configured = shared.configured();
    let backend = options
        .local_backend
        .or_else(|| {
            options
                .override_config
                .as_ref()
                .and_then(|config| config.local_backend)
        })
        .or_else(|| configured.as_ref().and_then(|config| config.local_backend))
        .unwrap_or(LocalBackendId::LmStudio);
    let config = shared.resolve(
        options.override_config.as_ref().or(configured.as_ref()),
        Some(backend),
    );
    let key = shared.key(&config);
    let timeout_ms = options.timeout_ms.unwrap_or_else(|| {
        if shared.host.env.is_truthy("UBUME_LOCAL_TIMEOUT_MS") {
            shared.local_timeout_ms
        } else if backend == LocalBackendId::Unsloth {
            8000.0
        } else {
            3000.0
        }
    });
    let check_options = LocalCheckOptions {
        timeout_ms: Some(timeout_ms),
        ..options.clone()
    };
    if check_options.fetch.is_some() {
        return Ok(check::check_local_provider(shared, &check_options, cancel).0);
    }

    let work = {
        let mut state = shared.state();
        if force {
            state.warm.remove(&key);
        }
        if !force
            && let Some((checked_at, result)) = state.warm.get(&key)
            && shared.now() - checked_at < FRESH_MS
        {
            return Ok(result.clone());
        }
        if let Some(pending) = state.in_flight.get(&key)
            && !pending.controller.is_cancelled()
        {
            let pending = Arc::clone(pending);
            drop(state);
            return subscribe(&pending, cancel);
        }
        let work = Arc::new(ValidationWork::default());
        state.in_flight.insert(key.clone(), Arc::clone(&work));
        work
    };

    let (prepared, generation) = check::prepare(shared, &check_options);
    let task = {
        let shared = Arc::clone(shared);
        let work = Arc::clone(&work);
        move || {
            let outcome = check::run_check(
                &shared,
                &check_options,
                &prepared,
                generation,
                Some(&work.controller),
            );
            settle(&shared, &work, &key, outcome);
        }
    };
    run_detached("local-validation", task);
    subscribe(&work, cancel)
}

/// Runs `task` on a thread of its own, or here when no thread can be started.
pub(super) fn run_detached(name: &str, task: impl FnOnce() + Send + 'static) {
    type Task = Box<dyn FnOnce() + Send>;
    let slot: Arc<Mutex<Option<Task>>> = Arc::new(Mutex::new(Some(Box::new(task))));
    let runner = Arc::clone(&slot);
    let spawned = thread::Builder::new()
        .name(name.to_string())
        .spawn(move || {
            let task = lock(&runner).take();
            if let Some(task) = task {
                task();
            }
        });
    if spawned.is_err() {
        let task = lock(&slot).take();
        if let Some(task) = task {
            task();
        }
    }
}

/// Records a finished check: a ready result whose discovery is still the current one stays
/// fresh, and the work leaves the in-flight list.
fn settle(shared: &Shared, work: &Arc<ValidationWork>, key: &str, outcome: CheckOutcome) {
    let (result, published) = outcome;
    {
        let mut state = shared.state();
        let current = state
            .discovery
            .get(key)
            .is_some_and(|cache| Arc::ptr_eq(cache, &published));
        if result.status == RouteReadiness::Ready && !work.controller.is_cancelled() && current {
            let now = shared.now();
            state.warm.insert(key.to_string(), (now, result.clone()));
        }
        if state
            .in_flight
            .get(key)
            .is_some_and(|pending| Arc::ptr_eq(pending, work))
        {
            state.in_flight.remove(key);
        }
    }
    *lock(&work.result) = Some(result);
    work.done.set();
}

/// Waits for `work`. Without a cancel token the caller waits to the end and the work can no
/// longer be cancelled by others leaving. With one, the caller stops waiting when it is
/// cancelled, and the work is cancelled once no caller is left waiting.
fn subscribe(
    work: &Arc<ValidationWork>,
    cancel: Option<&CancelToken>,
) -> Result<ProviderRouteValidationResult, String> {
    let result = |work: &ValidationWork| lock(&work.result).clone().unwrap_or_else(placeholder);
    let Some(cancel) = cancel else {
        lock(&work.subscribers).background = true;
        work.done.wait();
        return Ok(result(work));
    };
    if cancel.is_cancelled() {
        return Err(ABORTED.to_string());
    }
    lock(&work.subscribers).count += 1;
    let first: Arc<Mutex<Option<bool>>> = Arc::default();
    let wake = Latch::new();
    {
        let first = Arc::clone(&first);
        let wake = wake.clone();
        work.done.on_set(move || {
            lock(&first).get_or_insert(true);
            wake.set();
        });
    }
    let id = {
        let first = Arc::clone(&first);
        let wake = wake.clone();
        cancel.on_cancel(move || {
            lock(&first).get_or_insert(false);
            wake.set();
        })
    };
    wake.wait();
    cancel.remove(id);
    {
        let mut subscribers = lock(&work.subscribers);
        subscribers.count = subscribers.count.saturating_sub(1);
        if subscribers.count == 0 && !subscribers.background {
            work.controller.cancel();
        }
    }
    if *lock(&first) == Some(true) {
        Ok(result(work))
    } else {
        Err(ABORTED.to_string())
    }
}
