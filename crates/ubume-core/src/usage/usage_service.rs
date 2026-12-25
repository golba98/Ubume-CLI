//! Remembering usage answers per scope: a repeat within the cooldown is answered from the
//! cache, concurrent callers for one scope share a single provider request, and a failed
//! refresh keeps the last good answer on screen. The owner of a [`UsageService`] owns its
//! cache; adapters own their transport and receive the cancellation token of the caller that
//! started the request.

use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};

use ubume_text::js;

use crate::cancel::CancelToken;
use crate::clock::{Clock, Millis};
use crate::env::Env;
use crate::provider_launcher::types::ProviderId;
use crate::usage::normalize::is_decimal;
pub use crate::usage::types::UsageAdapter;
use crate::usage::types::{
    ProviderUsageSnapshot, UsageBillingMode, UsageFreshness, UsageRequestContext, UsageStatus,
};

/// How long a usage answer is reused before a refresh asks the provider again.
pub const DEFAULT_USAGE_COOLDOWN_MS: Millis = 30_000.0;
/// The longest cooldown the environment can set.
const MAX_USAGE_COOLDOWN_MS: Millis = 600_000.0;
/// The environment variable that overrides the cooldown, in seconds from 0 to 600.
pub const USAGE_COOLDOWN_ENV: &str = "UBUME_USAGE_COOLDOWN_SECONDS";
/// The message shown when a usage check failed without saying why.
const FALLBACK_FAILURE: &str = "Usage check failed.";

/// The refresh cooldown: `UBUME_USAGE_COOLDOWN_SECONDS` as milliseconds, at most ten minutes,
/// or 30 seconds when the variable is unset or not a plain decimal number.
pub fn resolve_usage_cooldown_ms(env: &Env) -> Millis {
    let Some(raw) = env.get(USAGE_COOLDOWN_ENV).map(js::trim) else {
        return DEFAULT_USAGE_COOLDOWN_MS;
    };
    if !is_decimal(raw) {
        return DEFAULT_USAGE_COOLDOWN_MS;
    }
    let seconds = raw.parse::<f64>().unwrap_or(f64::INFINITY);
    MAX_USAGE_COOLDOWN_MS.min(js::round(seconds * 1000.0))
}

crate::string_enum! {
    /// Where the snapshot in a [`UsageViewState`] came from.
    pub enum UsageOrigin {
        /// Read by the most recent request.
        Live = "live",
        /// Reused within the cooldown instead of asking the provider again.
        Cached = "cached",
        /// The latest request failed; this is the last snapshot that succeeded.
        Stale = "stale",
    }
}

/// What the usage panel shows for one scope.
#[derive(Debug, Clone, PartialEq)]
pub struct UsageViewState {
    /// The scope this state describes.
    pub scope_key: String,
    /// The snapshot to show; `None` before anything is known.
    pub snapshot: Option<ProviderUsageSnapshot>,
    /// Where the snapshot came from; `None` when there is none.
    pub origin: Option<UsageOrigin>,
    /// Whether a request for this scope is running.
    pub in_flight: bool,
    /// The message of the most recent attempt, when it failed.
    pub last_error: Option<String>,
    /// When a manual refresh contacts the provider again, in epoch milliseconds. Negative
    /// infinity plus the cooldown before the first attempt.
    pub next_refresh_at: Millis,
}

/// A request in progress that other callers can wait for.
#[derive(Default)]
struct Flight {
    result: Mutex<Option<UsageViewState>>,
    settled: Condvar,
}

impl Flight {
    fn publish(&self, view: UsageViewState) {
        *lock(&self.result) = Some(view);
        self.settled.notify_all();
    }

    fn wait(&self) -> UsageViewState {
        let mut result = lock(&self.result);
        loop {
            if let Some(view) = result.as_ref() {
                return view.clone();
            }
            result = self
                .settled
                .wait(result)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
    }
}

#[derive(Default)]
struct ScopeEntry {
    /// Tells this entry apart from one created after a [`UsageService::reset`].
    id: u64,
    /// The last snapshot that carried real data, not a failure to retrieve it.
    good: Option<ProviderUsageSnapshot>,
    /// The latest result, failures included.
    latest: Option<ProviderUsageSnapshot>,
    attempted_at: Option<Millis>,
    last_error: Option<String>,
    in_flight: Option<Arc<Flight>>,
}

#[derive(Default)]
struct State {
    entries: HashMap<String, ScopeEntry>,
    next_id: u64,
}

struct Shared {
    clock: Arc<dyn Clock>,
    cooldown_ms: Millis,
    state: Mutex<State>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Failures that keep an earlier good snapshot on screen.
fn is_failure(snapshot: &ProviderUsageSnapshot) -> bool {
    snapshot.status == UsageStatus::TemporarilyUnavailable
}

/// A per-scope usage cache. Clones share one cache, so it can be handed to worker threads.
#[derive(Clone)]
pub struct UsageService {
    shared: Arc<Shared>,
}

/// What [`UsageService::begin`] decided.
enum Begin {
    Ready(Box<UsageViewState>),
    Join(Arc<Flight>),
    Fetch(FetchTicket),
}

impl UsageService {
    /// A service with its own empty cache, reading time from `clock`.
    pub fn new(clock: Arc<dyn Clock>, cooldown_ms: Millis) -> UsageService {
        UsageService {
            shared: Arc::new(Shared {
                clock,
                cooldown_ms,
                state: Mutex::new(State::default()),
            }),
        }
    }

    /// A service whose cooldown comes from `UBUME_USAGE_COOLDOWN_SECONDS` in `env`.
    pub fn from_env(clock: Arc<dyn Clock>, env: &Env) -> UsageService {
        UsageService::new(clock, resolve_usage_cooldown_ms(env))
    }

    /// The refresh cooldown in milliseconds.
    pub fn cooldown_ms(&self) -> Millis {
        self.shared.cooldown_ms
    }

    /// What is known for a scope, without contacting the provider.
    pub fn peek(&self, scope_key: &str) -> UsageViewState {
        let state = lock(&self.shared.state);
        let origin = state
            .entries
            .get(scope_key)
            .and_then(|entry| entry.latest.as_ref())
            .map(|_| UsageOrigin::Cached);
        self.view_for(&state, scope_key, origin)
    }

    /// Usage for one scope, blocking until it is known. Within the cooldown the last result
    /// is reused and labelled `Cached`; a caller that arrives while a request for the scope
    /// is running waits for that request instead of starting another.
    pub fn request(
        &self,
        adapter: &dyn UsageAdapter,
        context: &UsageRequestContext,
        cancel: Option<&CancelToken>,
    ) -> UsageViewState {
        match self.begin(adapter, &context.scope_key, context.route.provider_id) {
            Begin::Ready(view) => *view,
            Begin::Join(flight) => flight.wait(),
            Begin::Fetch(mut ticket) => {
                let cancel = cancel.cloned().unwrap_or_default();
                let result = adapter.fetch(context, &cancel, self.shared.clock.as_ref());
                ticket.settle(result)
            }
        }
    }

    /// Starts a request without blocking: the cache is consulted and, when the provider has
    /// to be asked, the scope is marked in flight at once, so [`UsageService::peek`] shows it.
    /// The returned [`PendingUsage`] does the waiting, usually on a worker thread.
    pub fn start(
        &self,
        adapter: Arc<dyn UsageAdapter>,
        context: UsageRequestContext,
        cancel: Option<CancelToken>,
    ) -> PendingUsage {
        let step = match self.begin(
            adapter.as_ref(),
            &context.scope_key,
            context.route.provider_id,
        ) {
            Begin::Ready(view) => Step::Ready(view),
            Begin::Join(flight) => Step::Join(flight),
            Begin::Fetch(ticket) => Step::Fetch(Box::new(FetchJob {
                ticket,
                adapter,
                context,
                cancel: cancel.unwrap_or_default(),
            })),
        };
        PendingUsage { step }
    }

    /// Forgets every scope. A request already running finishes, but its answer is not kept.
    pub fn reset(&self) {
        lock(&self.shared.state).entries.clear();
    }

    fn begin(&self, adapter: &dyn UsageAdapter, scope_key: &str, provider_id: ProviderId) -> Begin {
        let shared = &self.shared;
        let mut state = lock(&shared.state);
        let state = &mut *state;
        let entry = state
            .entries
            .entry(scope_key.to_string())
            .or_insert_with(|| {
                state.next_id += 1;
                ScopeEntry {
                    id: state.next_id,
                    ..ScopeEntry::default()
                }
            });
        if let Some(flight) = &entry.in_flight {
            return Begin::Join(Arc::clone(flight));
        }
        if !adapter.passive()
            && entry.latest.is_some()
            && entry
                .attempted_at
                .is_some_and(|attempted| shared.clock.now_ms() - attempted < shared.cooldown_ms)
        {
            return Begin::Ready(Box::new(self.view_for(
                state,
                scope_key,
                Some(UsageOrigin::Cached),
            )));
        }
        entry.attempted_at = Some(shared.clock.now_ms());
        let flight = Arc::new(Flight::default());
        entry.in_flight = Some(Arc::clone(&flight));
        Begin::Fetch(FetchTicket {
            service: self.clone(),
            scope_key: scope_key.to_string(),
            entry_id: entry.id,
            provider_id,
            adapter_id: adapter.id().to_string(),
            flight,
            settled: false,
        })
    }

    fn view_for(
        &self,
        state: &State,
        scope_key: &str,
        origin: Option<UsageOrigin>,
    ) -> UsageViewState {
        let entry = state.entries.get(scope_key);
        let latest = entry.and_then(|entry| entry.latest.as_ref());
        let good = entry.and_then(|entry| entry.good.as_ref());
        let failed = latest.is_some_and(is_failure);
        let stale = failed && good.is_some();
        let shown = if stale { good } else { latest };
        UsageViewState {
            scope_key: scope_key.to_string(),
            snapshot: shown.cloned(),
            origin: match shown {
                Some(_) if stale => Some(UsageOrigin::Stale),
                Some(_) => origin,
                None => None,
            },
            in_flight: entry.is_some_and(|entry| entry.in_flight.is_some()),
            last_error: if failed {
                entry.and_then(|entry| entry.last_error.clone())
            } else {
                None
            },
            next_refresh_at: entry
                .and_then(|entry| entry.attempted_at)
                .unwrap_or(f64::NEG_INFINITY)
                + self.shared.cooldown_ms,
        }
    }
}

/// The right to finish one provider request: whoever holds it stores the answer and wakes
/// the callers waiting for it. Dropped unfinished (the adapter panicked, or the pending
/// request was abandoned), it records a failure so no waiter is left hanging.
struct FetchTicket {
    service: UsageService,
    scope_key: String,
    entry_id: u64,
    provider_id: ProviderId,
    adapter_id: String,
    flight: Arc<Flight>,
    settled: bool,
}

impl FetchTicket {
    fn settle(&mut self, result: Result<ProviderUsageSnapshot, String>) -> UsageViewState {
        self.settled = true;
        let snapshot = result.unwrap_or_else(|message| ProviderUsageSnapshot {
            provider_id: self.provider_id.id().to_string(),
            provider_label: self.provider_id.id().to_string(),
            scope_key: self.scope_key.clone(),
            account: None,
            billing_mode: UsageBillingMode::Unknown,
            status: UsageStatus::TemporarilyUnavailable,
            retrieved_at: None,
            freshness: UsageFreshness::Live,
            source: self.adapter_id.clone(),
            limits: Vec::new(),
            facts: Vec::new(),
            message: Some(message),
            description: None,
            links: None,
        });
        let view = {
            let mut state = lock(&self.service.shared.state);
            // After a reset the entry this request belonged to is gone; its answer is dropped.
            if let Some(entry) = state
                .entries
                .get_mut(&self.scope_key)
                .filter(|entry| entry.id == self.entry_id)
            {
                if is_failure(&snapshot) {
                    entry.last_error = Some(
                        snapshot
                            .message
                            .clone()
                            .unwrap_or_else(|| FALLBACK_FAILURE.to_string()),
                    );
                    entry.latest = Some(snapshot);
                } else {
                    entry.latest = Some(snapshot.clone());
                    entry.good = Some(snapshot);
                    entry.last_error = None;
                }
                entry.in_flight = None;
            }
            self.service
                .view_for(&state, &self.scope_key, Some(UsageOrigin::Live))
        };
        self.flight.publish(view.clone());
        view
    }
}

impl Drop for FetchTicket {
    fn drop(&mut self) {
        if !self.settled {
            self.settle(Err(FALLBACK_FAILURE.to_string()));
        }
    }
}

/// A provider request this caller has to run.
struct FetchJob {
    ticket: FetchTicket,
    adapter: Arc<dyn UsageAdapter>,
    context: UsageRequestContext,
    cancel: CancelToken,
}

enum Step {
    Ready(Box<UsageViewState>),
    Join(Arc<Flight>),
    Fetch(Box<FetchJob>),
}

/// A usage request begun with [`UsageService::start`]. [`PendingUsage::wait`] runs the
/// provider request when this caller started it, or waits for the caller that did.
pub struct PendingUsage {
    step: Step,
}

impl PendingUsage {
    /// The answer, when it was known without asking the provider.
    pub fn ready(&self) -> Option<&UsageViewState> {
        match &self.step {
            Step::Ready(view) => Some(view),
            _ => None,
        }
    }

    /// Whether waiting runs the provider request itself, rather than reusing an answer or
    /// waiting for another caller.
    pub fn fetches(&self) -> bool {
        matches!(self.step, Step::Fetch(_))
    }

    /// Blocks until the answer is known.
    pub fn wait(self) -> UsageViewState {
        match self.step {
            Step::Ready(view) => *view,
            Step::Join(flight) => flight.wait(),
            Step::Fetch(job) => {
                let FetchJob {
                    mut ticket,
                    adapter,
                    context,
                    cancel,
                } = *job;
                let clock = Arc::clone(&ticket.service.shared.clock);
                let result = adapter.fetch(&context, &cancel, clock.as_ref());
                ticket.settle(result)
            }
        }
    }
}
