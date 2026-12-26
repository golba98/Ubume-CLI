//! The reference's catalog tests (`modelCatalog.test.ts`), with providers that answer from
//! closures. A provider that the reference leaves pending here blocks its thread until the
//! test answers or the request is cancelled.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ubume_core::cancel::CancelToken;
use ubume_core::clock::{ManualClock, SystemClock};
use ubume_core::env::{Env, Platform};
use ubume_core::host::Host;
use ubume_core::models::model_catalog::{
    CatalogContext, ModelCatalog, catalog_context_key, provider_connection_key,
};
use ubume_core::provider_launcher::types::{
    LocalBackendId, ProviderWorkspaceConfig, ProviderWorkspaceOverride,
};
use ubume_core::provider_runtime::types::{
    DiagnosticValue, InventoryFreshness, ModelRefreshState, ProviderBackendKind, ProviderId,
    ProviderModel, ProviderModelDiscoveryResult, ProviderModelSource, ProviderRuntime,
    ReasoningControl, RefreshModelsOptions, RouteReadiness,
};

type Refresh = dyn Fn(&RefreshModelsOptions, &CancelToken) -> Result<ProviderModelDiscoveryResult, String>
    + Send
    + Sync;

struct Fake {
    provider_id: ProviderId,
    backend_kind: ProviderBackendKind,
    discover: Box<dyn Fn() -> ProviderModelDiscoveryResult + Send + Sync>,
    refresh: Box<Refresh>,
}

impl ProviderRuntime for Fake {
    fn provider_id(&self) -> ProviderId {
        self.provider_id
    }
    fn label(&self) -> String {
        self.provider_id.id().to_string()
    }
    fn backend_kind(&self) -> ProviderBackendKind {
        self.backend_kind
    }
    fn route_available(&self) -> bool {
        true
    }
    fn route_status(&self) -> String {
        "test".into()
    }
    fn launch_available(&self) -> bool {
        true
    }
    fn discover_models(&self) -> ProviderModelDiscoveryResult {
        (self.discover)()
    }
    fn refresh_models(
        &self,
        options: &RefreshModelsOptions,
        cancel: &CancelToken,
    ) -> Option<Result<ProviderModelDiscoveryResult, String>> {
        Some((self.refresh)(options, cancel))
    }
}

fn model(id: &str) -> ProviderModel {
    serde_json::from_value(ubume_json::json!({
        "id": id, "modelId": id, "label": id, "description": null,
        "defaultReasoningLevel": null, "supportedReasoningLevels": null, "source": "discovered"
    }))
    .unwrap()
}

fn ready(ids: &[&str]) -> ProviderModelDiscoveryResult {
    ProviderModelDiscoveryResult {
        complete: None,
        status: RouteReadiness::Ready,
        provider_id: ProviderId::Mistral,
        backend_kind: ProviderBackendKind::MistralVibeCliAuth,
        models: ids.iter().map(|id| model(id)).collect(),
        message: None,
        diagnostics: None,
        local_backend: None,
        freshness: None,
        refresh_state: None,
        verified_at: None,
    }
}

fn runtime_for(
    provider_id: ProviderId,
    refresh: impl Fn(
        &RefreshModelsOptions,
        &CancelToken,
    ) -> Result<ProviderModelDiscoveryResult, String>
    + Send
    + Sync
    + 'static,
) -> Arc<dyn ProviderRuntime> {
    Arc::new(Fake {
        provider_id,
        backend_kind: ProviderBackendKind::MistralVibeCliAuth,
        discover: Box::new(|| ready(&["one"])),
        refresh: Box::new(refresh),
    })
}

fn runtime(
    refresh: impl Fn(
        &RefreshModelsOptions,
        &CancelToken,
    ) -> Result<ProviderModelDiscoveryResult, String>
    + Send
    + Sync
    + 'static,
) -> Arc<dyn ProviderRuntime> {
    runtime_for(ProviderId::Mistral, refresh)
}

/// A provider answer the test gives later; the provider gives up when cancelled.
fn deferred() -> (
    Sender<ProviderModelDiscoveryResult>,
    impl Fn(&CancelToken) -> Result<ProviderModelDiscoveryResult, String> + Send + Sync,
) {
    let (sender, receiver) = channel();
    let receiver: Arc<Mutex<Receiver<ProviderModelDiscoveryResult>>> =
        Arc::new(Mutex::new(receiver));
    (sender, move |cancel: &CancelToken| {
        loop {
            if cancel.is_cancelled() {
                return Err("aborted".into());
            }
            match receiver
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_millis(5))
            {
                Ok(result) => return Ok(result),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return Err("gone".into()),
            }
        }
    })
}

/// Blocks until cancelled, like a promise that never settles.
fn never(cancel: &CancelToken) -> Result<ProviderModelDiscoveryResult, String> {
    while !cancel.is_cancelled() {
        std::thread::sleep(Duration::from_millis(2));
    }
    Err("aborted".into())
}

fn host() -> Host {
    Host::new(
        Platform::current(),
        Env::new(Platform::current()),
        "/nonexistent-ubume-home",
        "/tmp",
    )
}

fn context() -> CatalogContext {
    CatalogContext::new("/tmp/ubume-catalog-fixture")
}

fn forced() -> CatalogContext {
    CatalogContext {
        force_refresh: Some(true),
        ..context()
    }
}

fn clock() -> Arc<SystemClock> {
    Arc::new(SystemClock)
}

fn wait_until(condition: impl Fn() -> bool) {
    for _ in 0..2000 {
        if condition() {
            return;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    panic!("condition never held");
}

#[test]
fn initial_discovery_valid_ttl_reuse_expiry_and_forced_revalidation() {
    let time = ManualClock::new(10.0);
    let calls = Arc::new(AtomicUsize::new(0));
    let catalog = ModelCatalog::new(Arc::new(time.clone()));
    let counter = Arc::clone(&calls);
    let provider = runtime(move |_, _| {
        let call = counter.fetch_add(1, Ordering::SeqCst) + 1;
        Ok(ready(&[&format!("model-{call}")]))
    });
    let host = host();
    assert_eq!(
        catalog
            .refresh(Arc::clone(&provider), &host, &context())
            .freshness,
        Some(InventoryFreshness::Verified)
    );
    catalog.refresh(Arc::clone(&provider), &host, &context());
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    time.set_now_ms(10.0 + 300_001.0);
    catalog.refresh(Arc::clone(&provider), &host, &context());
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    catalog.refresh(provider, &host, &forced());
    assert_eq!(calls.load(Ordering::SeqCst), 3);
}

#[test]
fn simultaneous_forced_requests_share_one_pending_discovery() {
    let (answer, wait) = deferred();
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&calls);
    let provider = runtime(move |_, cancel| {
        counter.fetch_add(1, Ordering::SeqCst);
        wait(cancel)
    });
    let catalog = ModelCatalog::new(clock());
    let host = host();
    let first = catalog.start_refresh(Arc::clone(&provider), &host, &context());
    let second = catalog.start_refresh(provider, &host, &forced());
    assert!(first.shares_request_with(&second));
    assert_eq!(
        catalog.get(ProviderId::Mistral).unwrap().refresh_state,
        Some(ModelRefreshState::Loading)
    );
    answer.send(ready(&["one"])).unwrap();
    first.wait();
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[test]
fn failed_refresh_preserves_last_good_inventory_visibly_unverified() {
    for state in [
        ModelRefreshState::AuthRequired,
        ModelRefreshState::Unavailable,
        ModelRefreshState::Failed,
    ] {
        let fail = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let catalog = ModelCatalog::new(clock());
        let flag = Arc::clone(&fail);
        let provider = runtime(move |_, _| {
            Ok(if flag.load(Ordering::SeqCst) {
                ProviderModelDiscoveryResult {
                    status: RouteReadiness::NotConfigured,
                    refresh_state: Some(state),
                    message: Some("failure".into()),
                    ..ready(&[])
                }
            } else {
                ready(&["one"])
            })
        });
        let host = host();
        catalog.refresh(Arc::clone(&provider), &host, &context());
        fail.store(true, Ordering::SeqCst);
        let result = catalog.refresh(provider, &host, &forced());
        assert_eq!(result.models[0].model_id, "one");
        assert_eq!(result.freshness, Some(InventoryFreshness::Unverified));
        assert_eq!(result.refresh_state, Some(state));
    }
}

#[test]
fn successful_empty_discovery_replaces_previous_inventory_and_validates_removal() {
    let empty = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let catalog = ModelCatalog::new(clock());
    let flag = Arc::clone(&empty);
    let provider = runtime(move |_, _| {
        Ok(if flag.load(Ordering::SeqCst) {
            ready(&[])
        } else {
            ready(&["one", "one", "two"])
        })
    });
    let host = host();
    assert_eq!(
        catalog
            .refresh(Arc::clone(&provider), &host, &context())
            .models
            .len(),
        2
    );
    empty.store(true, Ordering::SeqCst);
    assert_eq!(
        catalog.refresh(provider, &host, &forced()).refresh_state,
        Some(ModelRefreshState::Empty)
    );
    assert!(catalog.get(ProviderId::Mistral).unwrap().models.is_empty());
}

#[test]
fn connection_changes_abort_old_generation_late_responses_cannot_overwrite_new_catalog() {
    let (old_answer, old_wait) = deferred();
    let (new_answer, new_wait) = deferred();
    let signals: Arc<Mutex<Vec<(String, CancelToken)>>> = Arc::default();
    let seen = Arc::clone(&signals);
    let provider = runtime(move |options, cancel| {
        let base = options
            .provider_config
            .as_ref()
            .and_then(|config| config.base_url.clone())
            .unwrap_or_default();
        seen.lock().unwrap().push((base.clone(), cancel.clone()));
        if base.contains("old") {
            old_wait(cancel)
        } else {
            new_wait(cancel)
        }
    });
    let catalog = ModelCatalog::new(clock());
    let host = host();
    let with_base = |base: &str| CatalogContext {
        provider_config: Some(ProviderWorkspaceOverride {
            base_url: Some(base.into()),
            ..ProviderWorkspaceOverride::default()
        }),
        ..context()
    };
    let first = catalog.start_refresh(
        Arc::clone(&provider),
        &host,
        &with_base("https://old.test/v1"),
    );
    let second = catalog.start_refresh(provider, &host, &with_base("https://new.test/v1"));
    wait_until(|| signals.lock().unwrap().len() == 2);
    let old_signal = signals
        .lock()
        .unwrap()
        .iter()
        .find(|(base, _)| base.contains("old"))
        .map(|(_, signal)| signal.clone())
        .unwrap();
    assert!(old_signal.is_cancelled());
    new_answer.send(ready(&["new"])).unwrap();
    second.wait();
    let _ = old_answer.send(ready(&["old"]));
    first.wait();
    assert_eq!(
        catalog.get(ProviderId::Mistral).unwrap().models[0].model_id,
        "new"
    );
}

#[test]
fn provider_identities_isolate_out_of_order_inventories() {
    let (finish, wait) = deferred();
    let catalog = ModelCatalog::new(clock());
    let host = host();
    let first = catalog.start_refresh(runtime(move |_, cancel| wait(cancel)), &host, &context());
    catalog.refresh(
        runtime_for(ProviderId::Anthropic, |_, _| {
            Ok(ProviderModelDiscoveryResult {
                provider_id: ProviderId::Anthropic,
                ..ready(&["claude"])
            })
        }),
        &host,
        &context(),
    );
    finish.send(ready(&["mistral"])).unwrap();
    first.wait();
    assert_eq!(
        catalog.get(ProviderId::Anthropic).unwrap().models[0].model_id,
        "claude"
    );
    assert_eq!(
        catalog.get(ProviderId::Mistral).unwrap().models[0].model_id,
        "mistral"
    );
}

#[test]
fn bounded_timeout_keeps_cached_models_and_cancels_provider() {
    let signal: Arc<Mutex<Option<CancelToken>>> = Arc::default();
    let seen = Arc::clone(&signal);
    let catalog = ModelCatalog::with_timeout(clock(), Duration::from_millis(5));
    let result = catalog.refresh(
        runtime(move |_, cancel| {
            *seen.lock().unwrap() = Some(cancel.clone());
            never(cancel)
        }),
        &host(),
        &context(),
    );
    wait_until(|| signal.lock().unwrap().is_some());
    assert!(signal.lock().unwrap().as_ref().unwrap().is_cancelled());
    assert_eq!(result.freshness, Some(InventoryFreshness::Unverified));
    assert_eq!(result.models[0].model_id, "one");
    assert_eq!(
        result.message.as_deref(),
        Some("Model discovery canceled or timed out; cached models are unverified.")
    );
}

#[test]
fn shutdown_cancels_pending_requests_without_reviving_catalog() {
    let catalog = ModelCatalog::new(clock());
    let pending = catalog.start_refresh(runtime(|_, cancel| never(cancel)), &host(), &context());
    catalog.dispose();
    pending.wait();
    assert!(catalog.get(ProviderId::Mistral).is_none());
}

#[test]
fn already_canceled_caller_does_not_hang() {
    let signal = CancelToken::new();
    signal.cancel();
    let result = ModelCatalog::new(clock()).refresh(
        runtime(|_, cancel| never(cancel)),
        &host(),
        &CatalogContext {
            signal: Some(signal),
            ..context()
        },
    );
    assert_eq!(result.freshness, Some(InventoryFreshness::Unverified));
}

#[test]
fn authentication_and_endpoint_identities_change_without_leaking_credentials_or_tracking_selection()
{
    let host = host();
    let base = CatalogContext {
        provider_config: Some(ProviderWorkspaceOverride {
            api_key: Some("fixture-secret".into()),
            base_url: Some("https://fixture.test/v1".into()),
            current_model: Some("old".into()),
            ..ProviderWorkspaceOverride::default()
        }),
        ..context()
    };
    let key = catalog_context_key(&host, ProviderId::Mistral, &base);
    assert!(!key.contains("fixture-secret"));
    let mut reselected = base.clone();
    if let Some(config) = reselected.provider_config.as_mut() {
        config.current_model = Some("new".into());
        config.current_reasoning = Some("high".into());
    }
    assert_eq!(
        catalog_context_key(&host, ProviderId::Mistral, &reselected),
        key
    );
    let mut rotated = base.clone();
    if let Some(config) = rotated.provider_config.as_mut() {
        config.api_key = Some("rotated".into());
    }
    assert_ne!(
        catalog_context_key(&host, ProviderId::Mistral, &rotated),
        key
    );
}

#[test]
fn rate_limit_retry_window_prevents_automatic_storms_manual_refresh_still_revalidates() {
    let calls = Arc::new(AtomicUsize::new(0));
    let catalog = ModelCatalog::new(Arc::new(ManualClock::new(10.0)));
    let counter = Arc::clone(&calls);
    let provider = runtime(move |_, _| {
        counter.fetch_add(1, Ordering::SeqCst);
        Ok(ProviderModelDiscoveryResult {
            status: RouteReadiness::NotConfigured,
            diagnostics: Some(
                [(
                    "retryAfterMs".to_string(),
                    DiagnosticValue::Number(10_000.0),
                )]
                .into_iter()
                .collect(),
            ),
            ..ready(&[])
        })
    });
    let host = host();
    catalog.refresh(Arc::clone(&provider), &host, &context());
    catalog.refresh(Arc::clone(&provider), &host, &context());
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    catalog.refresh(provider, &host, &forced());
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[test]
fn runtime_capability_rejection_updates_subscribers_without_allowing_stale_request_metadata_to_overwrite_refresh()
 {
    let catalog = ModelCatalog::new(clock());
    let provider = runtime(|_, _| Ok(ready(&["one"])));
    let host = host();
    catalog.refresh(Arc::clone(&provider), &host, &context());
    let old = catalog
        .get(ProviderId::Mistral)
        .unwrap()
        .find_model("one")
        .unwrap()
        .1;
    let notifications = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&notifications);
    let subscription = catalog.subscribe(move |_, _| {
        counter.fetch_add(1, Ordering::SeqCst);
    });
    assert!(catalog.amend_model(
        ProviderId::Mistral,
        "one",
        |model| ProviderModel {
            reasoning_control: Some(ReasoningControl::Unsupported),
            ..model.clone()
        },
        Some(old),
    ));
    assert_eq!(
        catalog.get(ProviderId::Mistral).unwrap().models[0].reasoning_control,
        Some(ReasoningControl::Unsupported)
    );
    assert_eq!(notifications.load(Ordering::SeqCst), 1);
    catalog.refresh(provider, &host, &forced());
    assert!(!catalog.amend_model(
        ProviderId::Mistral,
        "one",
        |model| ProviderModel {
            label: "stale".into(),
            ..model.clone()
        },
        Some(old),
    ));
    assert_eq!(
        catalog.get(ProviderId::Mistral).unwrap().models[0].label,
        "one"
    );
    assert!(catalog.unsubscribe(subscription));
}

#[test]
fn local_connection_keys_agree_whether_or_not_the_route_names_its_backend() {
    let host = host();
    let cwd = "/tmp/ubume-connection-key";
    let saved_unsloth: ProviderWorkspaceConfig =
        ubume_json::from_str(r#"{"providers":{"local":{"localBackend":"unsloth"}}}"#).unwrap();
    let empty = ProviderWorkspaceConfig::default();
    let key = |config: &ProviderWorkspaceConfig, route: Option<LocalBackendId>| {
        provider_connection_key(&host, ProviderId::Local, cwd, config, route)
    };
    assert_eq!(
        key(&saved_unsloth, None),
        key(&saved_unsloth, Some(LocalBackendId::Unsloth))
    );
    assert_eq!(
        key(&empty, None),
        key(&empty, Some(LocalBackendId::LmStudio))
    );
    assert_ne!(
        key(&saved_unsloth, None),
        key(&saved_unsloth, Some(LocalBackendId::LmStudio))
    );
}

#[test]
fn non_local_connection_keys_ignore_local_backend_selection() {
    let host = host();
    let cwd = "/tmp/ubume-connection-key";
    let config = ProviderWorkspaceConfig::default();
    assert_eq!(
        provider_connection_key(&host, ProviderId::Google, cwd, &config, None),
        provider_connection_key(
            &host,
            ProviderId::Google,
            cwd,
            &config,
            Some(LocalBackendId::Unsloth)
        )
    );
}

#[test]
fn forced_claude_refresh_replaces_cached_effort_restrictions_with_current_model_metadata() {
    let ids: Arc<Mutex<Vec<&'static str>>> = Arc::new(Mutex::new(vec!["low", "medium", "high"]));
    let snapshot = {
        let ids = Arc::clone(&ids);
        move || {
            let mut opus = model("claude-opus-5-5");
            opus.supported_reasoning_levels = Some(
                ids.lock()
                    .unwrap()
                    .iter()
                    .map(|id| {
                        serde_json::from_value(
                            ubume_json::json!({"id": id, "label": id, "description": null}),
                        )
                        .unwrap()
                    })
                    .collect(),
            );
            ProviderModelDiscoveryResult {
                provider_id: ProviderId::Anthropic,
                backend_kind: ProviderBackendKind::ClaudeCodeAuth,
                models: vec![opus],
                ..ready(&[])
            }
        }
    };
    let refresh = snapshot.clone();
    let provider: Arc<dyn ProviderRuntime> = Arc::new(Fake {
        provider_id: ProviderId::Anthropic,
        backend_kind: ProviderBackendKind::ClaudeCodeAuth,
        discover: Box::new(snapshot),
        refresh: Box::new(move |_, _| Ok(refresh())),
    });
    let catalog = ModelCatalog::new(clock());
    let host = host();
    catalog.refresh(Arc::clone(&provider), &host, &context());
    *ids.lock().unwrap() = vec!["low", "medium", "high", "xhigh", "max"];
    catalog.refresh(provider, &host, &forced());
    let levels: Vec<String> = catalog.get(ProviderId::Anthropic).unwrap().models[0]
        .supported_reasoning_levels
        .as_ref()
        .unwrap()
        .iter()
        .map(|level| level.id.clone())
        .collect();
    assert_eq!(levels, ["low", "medium", "high", "xhigh", "max"]);
    catalog.dispose();
}

#[test]
fn claude_alias_pin_changes_invalidate_only_claude_capability_identity() {
    let with_pin = |model: &str| {
        Host::new(
            Platform::current(),
            Env::from_pairs(
                Platform::current(),
                [("ANTHROPIC_DEFAULT_OPUS_MODEL", model)],
            ),
            "/nonexistent-ubume-home",
            "/tmp",
        )
    };
    let first_host = with_pin("claude-opus-5-5");
    let second_host = with_pin("claude-opus-4-6");
    let first = catalog_context_key(&first_host, ProviderId::Anthropic, &context());
    let google = catalog_context_key(&first_host, ProviderId::Google, &context());
    assert_ne!(
        catalog_context_key(&second_host, ProviderId::Anthropic, &context()),
        first
    );
    assert_eq!(
        catalog_context_key(&second_host, ProviderId::Google, &context()),
        google
    );
}

/// A finished refresh leaves nothing on the caller's token, and cancelling that token later
/// does not cancel the token a provider kept.
#[test]
fn completed_discoveries_detach_from_the_callers_token_even_when_an_adapter_retains_the_signal() {
    let signals: Arc<Mutex<Vec<CancelToken>>> = Arc::default();
    let seen = Arc::clone(&signals);
    let catalog = ModelCatalog::new(clock());
    let provider = runtime(move |_, cancel| {
        seen.lock().unwrap().push(cancel.clone());
        Ok(ready(&["one"]))
    });
    let caller = CancelToken::new();
    let host = host();
    for _ in 0..100 {
        catalog.refresh(
            Arc::clone(&provider),
            &host,
            &CatalogContext {
                signal: Some(caller.clone()),
                ..forced()
            },
        );
    }
    assert_eq!(caller.callback_count(), 0);
    caller.cancel();
    let signals = signals.lock().unwrap();
    assert_eq!(signals.len(), 100);
    assert!(signals.iter().all(|signal| !signal.is_cancelled()));
    assert_eq!(catalog.diagnostics().pending, 0);
    catalog.dispose();
}

/// The provider's own list is asked for only when a refresh starts with nothing to show, and
/// the provider may read the catalog while giving it.
#[test]
fn listed_models_are_read_only_when_a_refresh_starts_with_nothing_to_show() {
    let listed = Arc::new(AtomicUsize::new(0));
    let catalog = ModelCatalog::new(clock());
    let count = Arc::clone(&listed);
    let consulted = catalog.clone();
    let provider: Arc<dyn ProviderRuntime> = Arc::new(Fake {
        provider_id: ProviderId::Mistral,
        backend_kind: ProviderBackendKind::MistralVibeCliAuth,
        discover: Box::new(move || {
            count.fetch_add(1, Ordering::SeqCst);
            // Reading the catalog from here must not block.
            let _ = consulted.get(ProviderId::Mistral);
            ready(&["listed"])
        }),
        refresh: Box::new(|_, _| Ok(ready(&["one"]))),
    });
    let host = host();

    catalog.refresh(Arc::clone(&provider), &host, &context());
    assert_eq!(listed.load(Ordering::SeqCst), 1, "the first refresh");
    catalog.refresh(Arc::clone(&provider), &host, &context());
    assert_eq!(listed.load(Ordering::SeqCst), 1, "an answer still fresh");
    catalog.refresh(Arc::clone(&provider), &host, &forced());
    assert_eq!(
        listed.load(Ordering::SeqCst),
        1,
        "a refresh with a list to show"
    );

    catalog.invalidate(ProviderId::Mistral);
    catalog.refresh(Arc::clone(&provider), &host, &context());
    let after_invalidate = listed.load(Ordering::SeqCst);
    catalog.refresh(Arc::clone(&provider), &host, &context());
    assert_eq!(listed.load(Ordering::SeqCst), after_invalidate);
    catalog.dispose();
}

#[test]
fn listeners_hear_the_loading_list_then_the_published_one() {
    let heard: Arc<Mutex<Vec<Option<ModelRefreshState>>>> = Arc::default();
    let log = Arc::clone(&heard);
    let catalog = ModelCatalog::new(clock());
    catalog.subscribe(move |_, snapshot| log.lock().unwrap().push(snapshot.refresh_state));
    let result = catalog.refresh(runtime(|_, _| Ok(ready(&["one"]))), &host(), &context());
    assert!(catalog.get(ProviderId::Mistral).unwrap().same(&result));
    assert_eq!(
        *heard.lock().unwrap(),
        [
            Some(ModelRefreshState::Loading),
            Some(ModelRefreshState::Refreshed)
        ]
    );
    assert_eq!(result.models[0].provider_id, Some(ProviderId::Mistral));
    assert_eq!(
        result.models[0].source,
        Some(ProviderModelSource::Discovered)
    );
}
