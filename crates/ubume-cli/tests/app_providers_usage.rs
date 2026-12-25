//! The `/usage` panel's state, with the reference's own tests of `useProviderUsage`.

mod app_support;

use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread;

use app_support::{app, prepared, run_app};
use ubume_cli::app::App;
use ubume_cli::app::providers::use_provider_usage::{
    open_usage_panel, usage_refresh_available_at, usage_scope_key, usage_view,
};
use ubume_cli::runtime::event_loop::Poster;
use ubume_core::cancel::CancelToken;
use ubume_core::clock::{Clock, ManualClock};
use ubume_core::provider_launcher::types::ProviderId;
use ubume_core::provider_runtime::types::{ProviderBackendKind, ProviderRoute};
use ubume_core::session::types::Screen;
use ubume_core::usage::registry::UsageTarget;
use ubume_core::usage::types::{ProviderUsageSnapshot, UsageAdapter, UsageRequestContext};
use ubume_core::usage::usage_service::{UsageOrigin, UsageService};

/// A reader that says it started and then waits to be released.
struct HeldAdapter {
    id: &'static str,
    passive: bool,
    started: Mutex<Sender<()>>,
    release: Mutex<Receiver<()>>,
}

impl UsageAdapter for HeldAdapter {
    fn id(&self) -> &str {
        self.id
    }

    fn passive(&self) -> bool {
        self.passive
    }

    fn fetch(
        &self,
        context: &UsageRequestContext,
        _cancel: &CancelToken,
        _clock: &dyn Clock,
    ) -> Result<ProviderUsageSnapshot, String> {
        self.started.lock().expect("lock").send(()).expect("told");
        self.release
            .lock()
            .expect("lock")
            .recv()
            .map_err(|error| error.to_string())?;
        Ok(ubume_json::from_str(&format!(
            r#"{{"providerId":"{}","providerLabel":"{}","scopeKey":"{}","billingMode":"subscription","status":"available","retrievedAt":1,"freshness":"live","source":"{}","limits":[],"facts":[]}}"#,
            context.route.provider_id.id(),
            self.id,
            context.scope_key,
            self.id,
        ))
        .expect("a snapshot"))
    }
}

struct Held {
    adapter: Arc<HeldAdapter>,
    started: Receiver<()>,
    release: Sender<()>,
}

fn held(id: &'static str, passive: bool) -> Held {
    let (started_tx, started) = channel();
    let (release, release_rx) = channel();
    Held {
        adapter: Arc::new(HeldAdapter {
            id,
            passive,
            started: Mutex::new(started_tx),
            release: Mutex::new(release_rx),
        }),
        started,
        release,
    }
}

fn route(provider: ProviderId, kind: ProviderBackendKind) -> ProviderRoute {
    ProviderRoute {
        provider_id: provider,
        model_id: "m".to_string(),
        backend_kind: kind,
        reasoning: None,
        local_backend: None,
    }
}

fn codex() -> ProviderRoute {
    route(ProviderId::Openai, ProviderBackendKind::CodexCliAuth)
}

fn claude() -> ProviderRoute {
    route(ProviderId::Anthropic, ProviderBackendKind::ClaudeCodeAuth)
}

/// An application whose usage readers are the held ones; the codex scope is "codex" and every
/// other is "claude".
fn setup(passive_claude: bool) -> (App, Held, Held, UsageService) {
    let (_sandbox, host) = prepared();
    // The sandbox lives as long as the test process needs its files.
    std::mem::forget(_sandbox);
    let mut app = app(&host, &[]);
    let codex_reader = held("codex", false);
    let claude_reader = held("claude", passive_claude);
    let (codex_adapter, claude_adapter) = (
        Arc::clone(&codex_reader.adapter),
        Arc::clone(&claude_reader.adapter),
    );
    let service = UsageService::new(Arc::new(ManualClock::new(0.0)), 0.0);
    assert!(app.hooks.provider_usage.set_seams(
        service.clone(),
        Box::new(move |route, _| {
            let codex = route.provider_id == ProviderId::Openai;
            UsageTarget {
                adapter: if codex {
                    codex_adapter.clone()
                } else {
                    claude_adapter.clone()
                },
                route: route.clone(),
                scope_key: if codex { "codex" } else { "claude" }.to_string(),
            }
        }),
    ));
    app.state.conversation_route_override.set(Some(codex()));
    ubume_cli::runtime::event_loop::Application::commit(&mut app);
    (app, codex_reader, claude_reader, service)
}

fn label(app: &App) -> Option<String> {
    usage_view(app)
        .snapshot
        .map(|snapshot| snapshot.provider_label)
}

/// Waits on another thread until a reader has started, then runs `step` in the application.
fn after_start(
    poster: Poster<App>,
    started: Receiver<()>,
    step: impl FnOnce(&mut App) + Send + 'static,
) {
    thread::spawn(move || {
        started.recv().expect("the reader started");
        poster.post(move |app, _| step(app));
    });
}

/// Leaves the panel. Its one-second clock runs for as long as it is open, and these tests end
/// when nothing is left to wait for.
fn close_panel(app: &mut App) {
    app.state.screen.set(Screen::Main);
}

#[test]
fn opening_usage_switches_to_the_panel_and_starts_one_retrieval() {
    let (mut app, codex_reader, _claude, _service) = setup(false);
    let release = codex_reader.release.clone();
    run_app(&mut app, move |app, cx| {
        open_usage_panel(app, cx);
        after_start(cx.poster(), codex_reader.started, move |app| {
            assert_eq!(*app.state.screen.get(), Screen::UsagePanel);
            assert!(usage_view(app).in_flight);
            close_panel(app);
            release.send(()).expect("released");
        });
    });
    assert_eq!(label(&app).as_deref(), Some("codex"));
    assert_eq!(usage_view(&app).origin, Some(UsageOrigin::Live));
    assert!(!usage_view(&app).in_flight);
}

#[test]
fn a_result_for_the_previous_provider_never_replaces_the_new_providers_view() {
    let (mut app, codex_reader, _claude, service) = setup(false);
    let release = codex_reader.release.clone();
    run_app(&mut app, move |app, cx| {
        open_usage_panel(app, cx);
        let poster = cx.poster();
        after_start(poster.clone(), codex_reader.started, move |app| {
            app.state.conversation_route_override.set(Some(claude()));
            // The next batch is a frame later, with the new provider drawn.
            let _ = &poster;
            let release = release.clone();
            poster.post(move |app, _| {
                assert_eq!(usage_scope_key(app), "claude");
                close_panel(app);
                release.send(()).expect("released");
            });
        });
    });
    assert_eq!(usage_scope_key(&app), "claude");
    assert_eq!(usage_view(&app).scope_key, "claude");
    assert!(usage_view(&app).snapshot.is_none());
    // The finished Codex result is still cached for when Codex is selected again.
    let cached = service
        .peek("codex")
        .snapshot
        .map(|snapshot| snapshot.provider_label);
    assert_eq!(cached.as_deref(), Some("codex"));
    run_app(&mut app, |app, _| {
        app.state.conversation_route_override.set(Some(codex()));
    });
    assert_eq!(label(&app).as_deref(), Some("codex"));
    assert_eq!(usage_view(&app).origin, Some(UsageOrigin::Cached));
}

#[test]
fn a_passive_reader_has_no_refresh_deadline_and_others_show_the_views() {
    let (mut app, _codex, _claude, _service) = setup(true);
    assert_eq!(
        usage_refresh_available_at(&app),
        usage_view(&app).next_refresh_at
    );
    run_app(&mut app, |app, _| {
        app.state.conversation_route_override.set(Some(claude()));
    });
    assert_eq!(usage_refresh_available_at(&app), 0.0);
}
