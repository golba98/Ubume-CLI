//! The shared local harness, created on the first local run instead of at startup: most
//! sessions never use it. Shutting down or closing a session needs nothing created; before
//! the first run there is no harness child, browser or session to release.

use std::sync::{Arc, Mutex, PoisonError};

use super::messages::{HarnessError, abort_error};
use super::runtime::{LocalHarnessProcess, LocalHarnessRunner, run_local_harness};
use crate::cancel::CancelToken;
use crate::host::Host;
use crate::provider_runtime::types::ProviderChatRequest;
use crate::providers::types::SharedRunHandlers;

/// Makes the shared runner on first use.
pub type RunnerFactory = Box<dyn Fn() -> Arc<dyn LocalHarnessRunner> + Send + Sync>;

/// The one harness runner the app shares, made when a local run first needs it.
pub struct LazyLocalHarness {
    factory: RunnerFactory,
    runner: Mutex<Option<Arc<dyn LocalHarnessRunner>>>,
}

impl LazyLocalHarness {
    /// A harness made by `factory` on the first run.
    pub fn new(factory: RunnerFactory) -> LazyLocalHarness {
        LazyLocalHarness {
            factory,
            runner: Mutex::new(None),
        }
    }

    /// The real harness for `host`, started on the first run.
    pub fn for_host(host: Host) -> LazyLocalHarness {
        LazyLocalHarness::new(Box::new(move || {
            Arc::new(LocalHarnessProcess::new(host.clone())) as Arc<dyn LocalHarnessRunner>
        }))
    }

    fn current(&self) -> Option<Arc<dyn LocalHarnessRunner>> {
        self.runner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Runs one request through the shared harness (see [`run_local_harness`]). A run
    /// cancelled while the harness was first being made never starts it.
    pub fn run_local_harness(
        &self,
        request: ProviderChatRequest,
        handlers: SharedRunHandlers,
        cancel: &CancelToken,
    ) -> Result<String, HarnessError> {
        let runner = match self.current() {
            Some(runner) => runner,
            None => {
                let runner = {
                    let mut slot = self.runner.lock().unwrap_or_else(PoisonError::into_inner);
                    Arc::clone(slot.get_or_insert_with(|| (self.factory)()))
                };
                if cancel.is_cancelled() {
                    return Err(abort_error());
                }
                runner
            }
        };
        run_local_harness(&*runner, request, handlers, cancel)
    }

    /// Shuts the shared harness down, if it was ever made.
    pub fn shutdown_local_harness(&self) {
        if let Some(runner) = self.current() {
            runner.shutdown();
        }
    }

    /// Closes a saved harness session, if there is one and the harness was ever made.
    pub fn close_local_harness_session(
        &self,
        session_id: Option<&str>,
    ) -> Result<(), HarnessError> {
        match (session_id.filter(|id| !id.is_empty()), self.current()) {
            (Some(session_id), Some(runner)) => runner.close_session(session_id),
            _ => Ok(()),
        }
    }

    /// Whether the shared harness has been asked for, which startup-cost checks rely on.
    pub fn is_local_harness_runtime_requested(&self) -> bool {
        self.current().is_some()
    }

    /// Replaces the shared runner, terminating the one it replaces.
    pub fn replace_runner(&self, runner: Arc<dyn LocalHarnessRunner>) {
        let previous = self
            .runner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .replace(runner);
        if let Some(previous) = previous {
            previous.terminate();
        }
    }
}
