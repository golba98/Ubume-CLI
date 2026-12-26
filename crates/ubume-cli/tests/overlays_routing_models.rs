//! The model picker and the reasoning picker: what each key does in the application, worked
//! out from `OverlayPanels.tsx`, `useModelSelection.ts` and `useProviderRoute.ts`.

mod app_models;
mod app_overlays;
mod app_support;
mod overlays_routing;

use std::sync::Arc;
use std::sync::atomic::Ordering;

use app_models::{FakeRuntime, model, ready};
use app_overlays::{Step, call, notices};
use overlays_routing::{DOWN, ENTER, ESC, Setup, check, keys, run, saved, settle, shown};
use ubume_cli::app::models::use_model_catalog::ensure_provider_models;
use ubume_cli::app::overlays::use_overlay_routing::{open_model_picker, open_reasoning_picker};
use ubume_core::provider_launcher::types::ProviderId;
use ubume_core::provider_runtime::types::{ProviderBackendKind, ProviderModel, ReasoningControl};
use ubume_core::session::types::Screen;

const CLAUDE: ProviderBackendKind = ProviderBackendKind::ClaudeCodeAuth;

/// Claude with these models, installed in place of the real runtime.
fn claude_with(models: Vec<ProviderModel>) -> (Arc<FakeRuntime>, Step) {
    let fake = FakeRuntime::new(ProviderId::Anthropic, CLAUDE, models, |_| {
        Ok(ready(ProviderId::Anthropic, CLAUDE))
    });
    let installed = Arc::clone(&fake);
    let step = call(move |app, _| {
        installed.install(&app.services.registry);
        app.state.registry_nonce.update(|nonce| nonce + 1);
    });
    (fake, step)
}

fn open_models() -> Step {
    call(open_model_picker)
}

// ─── Model picker ────────────────────────────────────────────────────────────────────────

#[test]
fn enter_chooses_the_highlighted_model_and_hands_the_keys_back() {
    let (fake, install) = claude_with(vec![model("opus"), model("sonnet")]);
    let mut steps = vec![install];
    steps.extend(settle(2));
    steps.push(open_models());
    steps.extend(settle(3));
    steps.push(check(|app| assert!(app.state.model_picker_open)));
    steps.extend(keys(&[DOWN, ENTER]));
    steps.extend(settle(8));
    let (ran, held) = run(&Setup::claude(), steps);
    // The model was checked on its provider, and became the saved route.
    let checked = fake.validations.lock().expect("validations").clone();
    assert_eq!(checked.len(), 1, "{checked:?}");
    assert_eq!(checked[0].provider_id, ProviderId::Anthropic);
    assert_eq!(checked[0].model_id, "sonnet");
    let route = saved(&held.host).active_route.expect("a route");
    assert_eq!(route.model_id, "sonnet");
    // The flag was cleared before the change started, so finishing it gave the keys to the
    // composer and did not keep the picker.
    assert!(!ran.app.state.model_picker_open);
    assert_eq!(ran.screen, Screen::Main);
    assert_eq!(ran.app.focus.active_id(), Some("composer"));
}

#[test]
fn escape_closes_the_model_picker_and_forgets_the_pending_provider() {
    let mut steps = vec![call(|app, _| {
        app.state
            .pending_route_provider_id
            .set(Some(ProviderId::Google));
    })];
    steps.extend(settle(2));
    steps.push(open_models());
    steps.extend(settle(3));
    steps.push(check(|app| {
        assert_eq!(*app.state.screen.get(), Screen::ModelPicker);
        assert!(app.state.model_picker_open);
    }));
    steps.extend(keys(&[ESC]));
    steps.extend(settle(3));
    let (ran, _held) = run(&Setup::claude(), steps);
    assert_eq!(ran.screen, Screen::Main);
    assert!(!ran.app.state.model_picker_open);
    assert!(ran.app.state.pending_route_provider_id.get().is_none());
    assert_eq!(ran.app.focus.active_id(), Some("composer"));
}

#[test]
fn r_refreshes_the_models_of_the_pickers_provider_and_the_list_follows() {
    let (fake, install) = claude_with(vec![model("opus"), model("sonnet")]);
    *fake.listed.lock().expect("listed") =
        Some(vec![model("opus"), model("sonnet"), model("haiku")]);
    let mut steps = vec![install];
    steps.extend(settle(2));
    steps.push(open_models());
    steps.extend(settle(3));
    steps.push(Step::Snap);
    steps.extend(keys(&["r"]));
    steps.extend(settle(8));
    steps.push(Step::Snap);
    let (ran, _held) = run(&Setup::claude(), steps);
    assert_eq!(fake.refreshes.load(Ordering::SeqCst), 1);
    let before = shown(&ran.pictures[0]);
    assert!(!before.contains("haiku"), "{before}");
    let after = shown(&ran.pictures[1]);
    assert!(after.contains("haiku"), "{after}");
    let said = notices(&ran.app);
    assert_eq!(
        said,
        [
            (
                "Model discovery".to_string(),
                "Refreshing models for Anthropic...".to_string()
            ),
            (
                "Model discovery".to_string(),
                "Loaded 3 models for Anthropic.".to_string()
            ),
        ]
    );
}

#[test]
fn the_highlight_stays_on_its_model_when_the_list_changes_under_the_picker() {
    let mut steps = settle(2);
    steps.push(open_models());
    steps.extend(settle(3));
    steps.extend(keys(&[DOWN]));
    steps.push(Step::Snap);
    steps.push(call(|app, _| {
        let mut capabilities = app
            .state
            .model_capabilities
            .get()
            .clone()
            .expect("the cached models");
        capabilities
            .models
            .retain(|entry| entry.model != "gpt-5.1-codex");
        app.state.model_capabilities.set(Some(capabilities));
    }));
    steps.extend(settle(4));
    steps.push(Step::Snap);
    let (ran, _held) = run(&Setup::codex(), steps);
    let before = shown(&ran.pictures[0]);
    assert!(before.contains("> GPT-5.1 "), "{before}");
    assert!(!before.contains("> GPT-5.1 Codex"), "{before}");
    let after = shown(&ran.pictures[1]);
    assert!(!after.contains("GPT-5.1 Codex"), "{after}");
    assert!(after.contains("> GPT-5.1 "), "{after}");
}

#[test]
fn the_picker_says_while_a_refresh_is_under_way_and_stops_when_it_is_done() {
    let mut steps = settle(2);
    steps.push(open_models());
    steps.extend(settle(3));
    steps.push(Step::Snap);
    steps.push(call(|app, _| {
        app.state.provider_model_loading.update(|loading| {
            let mut loading = loading.clone();
            loading.insert(ProviderId::Anthropic, true);
            loading
        });
    }));
    steps.extend(settle(3));
    steps.push(Step::Snap);
    steps.push(call(|app, _| {
        app.state.provider_model_loading.update(|loading| {
            let mut loading = loading.clone();
            loading.insert(ProviderId::Anthropic, false);
            loading
        });
    }));
    steps.extend(settle(3));
    steps.push(Step::Snap);
    let (ran, _held) = run(&Setup::claude(), steps);
    assert!(!shown(&ran.pictures[0]).contains("Refreshing model inventory"));
    let busy = shown(&ran.pictures[1]);
    assert!(busy.contains("Refreshing model inventory…"), "{busy}");
    assert!(!shown(&ran.pictures[2]).contains("Refreshing model inventory"));
}

#[test]
fn a_local_server_that_is_down_says_so_in_the_picker() {
    let mut steps = settle(2);
    steps.push(open_models());
    steps.extend(settle(6));
    steps.push(Step::Snap);
    let (ran, _held) = run(&Setup::local_down(), steps);
    let screen = shown(&ran.pictures[0]);
    assert!(screen.contains("Select model · LM Studio"), "{screen}");
    assert!(screen.contains("Local provider unavailable"), "{screen}");
    assert!(
        screen.contains("Press Refresh models to retry."),
        "{screen}"
    );
}

// ─── Reasoning picker ────────────────────────────────────────────────────────────────────

fn open_reasoning() -> Step {
    call(open_reasoning_picker)
}

#[test]
fn choosing_a_level_sets_it_says_so_and_closes_the_picker() {
    let mut steps = settle(2);
    steps.push(open_reasoning());
    steps.extend(settle(3));
    steps.push(Step::Snap);
    steps.extend(keys(&[DOWN, ENTER]));
    steps.extend(settle(3));
    let (ran, held) = run(&Setup::codex(), steps);
    assert!(shown(&ran.pictures[0]).contains("Select reasoning level"));
    assert_eq!(ran.screen, Screen::Main);
    assert_eq!(
        notices(&ran.app),
        [(
            "Reasoning updated".to_string(),
            "Reasoning level is now High.".to_string()
        )]
    );
    assert_eq!(ran.app.derived.runtime().reasoning_level, "high");
    // Codex keeps its choice with the provider's defaults.
    let config = saved(&held.host);
    let openai = config
        .providers
        .as_ref()
        .and_then(|providers| providers.get(&ProviderId::Openai))
        .expect("openai settings");
    assert_eq!(openai.current_reasoning.as_deref(), Some("high"));
}

#[test]
fn escape_closes_the_reasoning_picker_without_a_change() {
    let mut steps = settle(2);
    steps.push(open_reasoning());
    steps.extend(settle(3));
    steps.extend(keys(&[DOWN, ESC]));
    steps.extend(settle(3));
    let (ran, _held) = run(&Setup::codex(), steps);
    assert_eq!(ran.screen, Screen::Main);
    assert!(notices(&ran.app).is_empty());
    assert_eq!(ran.app.derived.runtime().reasoning_level, "medium");
}

/// The budget editor is only reachable in the reference once Claude Code has reported a
/// budget, which no test can make it do, so these tests choose the screen directly.
fn open_budget() -> Vec<Step> {
    let mut steps = vec![call(|app, _| app.state.screen.set(Screen::ReasoningPicker))];
    steps.extend(settle(3));
    steps
}

#[test]
fn escape_closes_the_reasoning_screen_even_with_no_levels_to_show() {
    let mut steps = settle(2);
    steps.extend(open_budget());
    steps.extend(keys(&["5", "0", ESC]));
    steps.extend(settle(3));
    let (ran, _held) = run(&Setup::claude(), steps);
    assert_eq!(ran.screen, Screen::Main);
    assert!(notices(&ran.app).is_empty());
}

/// The saved route with a token budget for its model.
fn with_budget() -> Setup {
    let mut setup = Setup::claude();
    setup.providers["activeRoute"]["reasoning"] = "budget:2048".into();
    setup
}

/// The active model takes a token budget, as Claude Code's live discovery can report.
fn budget_model() -> Vec<Step> {
    let mut opus = model("opus");
    opus.reasoning_control = Some(ReasoningControl::Budget {
        min: 1024,
        max: 32000,
        default: -1,
        auto: true,
        can_disable: true,
    });
    let (_, install) = claude_with(vec![opus]);
    let mut steps = vec![install];
    steps.extend(settle(2));
    steps.push(call(|app, cx| {
        let _ = ensure_provider_models(app, cx, ProviderId::Anthropic, true);
    }));
    steps.extend(settle(4));
    steps.extend(open_budget());
    steps
}

#[test]
fn a_typed_budget_is_saved_with_enter() {
    let mut steps = budget_model();
    steps.push(Step::Snap);
    steps.extend(keys(&["4", "0", "0", "0"]));
    steps.push(Step::Snap);
    steps.extend(keys(&[ENTER]));
    steps.extend(settle(3));
    let (ran, held) = run(&with_budget(), steps);
    let before = shown(&ran.pictures[0]);
    assert!(before.contains("Thinking budget: "), "{before}");
    assert!(before.contains("1024–32000 tokens"), "{before}");
    let typed = shown(&ran.pictures[1]);
    assert!(typed.contains("› Thinking budget: 4000"), "{typed}");
    assert_eq!(ran.screen, Screen::Main);
    assert_eq!(notices(&ran.app).len(), 1, "{:?}", notices(&ran.app));
    let route = saved(&held.host).active_route.expect("a route");
    assert_eq!(route.reasoning.as_deref(), Some("budget:4000"));
}

#[test]
fn a_budget_out_of_range_is_not_taken_and_escape_leaves_the_old_one() {
    let mut steps = budget_model();
    steps.extend(keys(&["1", "2", ENTER]));
    steps.extend(settle(2));
    steps.push(check(|app| {
        assert_eq!(*app.state.screen.get(), Screen::ReasoningPicker);
    }));
    steps.extend(keys(&[ESC]));
    steps.extend(settle(3));
    let (ran, held) = run(&with_budget(), steps);
    assert_eq!(ran.screen, Screen::Main);
    assert!(notices(&ran.app).is_empty());
    let route = saved(&held.host).active_route.expect("a route");
    assert_eq!(route.reasoning.as_deref(), Some("budget:2048"));
}
