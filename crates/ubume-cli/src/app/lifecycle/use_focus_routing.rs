//! Port of `src/app/lifecycle/useFocusRouting.ts`: keyboard focus between the composer and
//! the overlays.
//!
//! The focus manager has no notion of screens, so every change of screen focuses that
//! screen's target. Work that finishes later (a model check, a discovery, the end of a run)
//! must not move focus on its own: it goes through [`return_to_chat_mode`], which keeps an
//! explicitly opened model picker focused instead of jumping back to the composer.
//!
//! [`input_debug_snapshot`] describes the input state for the input diagnostics channel.

use ubume_core::perf::debug_log::StdinDebugState;
use ubume_core::perf::{Channel, trace};
use ubume_core::session::types::Screen;
use ubume_json::{Object, Value};
use ubume_ui::input::focus::{FocusTargetId, get_focus_target_for_screen};

use crate::app::App;
use crate::app::state::app_state::InputMode;
use crate::runtime::effects::Effect;
use crate::runtime::event_loop::Cx;

/// What only this module remembers: what its effects last ran for.
#[derive(Default)]
pub struct FocusRoutingHook {
    leave_theme_picker: Effect<Screen>,
    bump_composer: Effect<Screen>,
    route_focus: Effect<(Screen, u64)>,
}

impl FocusRoutingHook {
    /// Makes the changes to its own drawn state count. Returns whether anything changed.
    pub fn commit(&mut self) -> bool {
        false
    }
}

/// The id the reference gives an input mode.
fn input_mode_id(mode: InputMode) -> &'static str {
    match mode {
        InputMode::Chat => "chat/input",
        InputMode::ModelPicker => "model-picker",
    }
}

/// What the input diagnostics record about the application's input state: the screen as last
/// drawn, which part of the screen the keys are meant for, and what is in flight. What the
/// reference reads from the stdin object is `null` here: the terminal cannot tell.
pub fn input_debug_snapshot(app: &App) -> Object {
    input_debug_snapshot_with(app, Object::new())
}

/// [`input_debug_snapshot`] with `extra` fields added after the usual ones. A field of the
/// same name takes the place of the usual one.
pub fn input_debug_snapshot_with(app: &App, extra: Object) -> Object {
    let screen = *app.state.screen.get();
    let mut snapshot = Object::new();
    snapshot.insert("screen".into(), Value::from(screen.id()));
    snapshot.insert(
        "mode".into(),
        Value::from(input_mode_id(app.state.intended_input_mode)),
    );
    snapshot.insert(
        "modelPickerOpen".into(),
        Value::from(screen == Screen::ModelPicker),
    );
    snapshot.insert(
        "composerEnabled".into(),
        Value::from(screen == Screen::Main),
    );
    snapshot.insert("inputLocked".into(), Value::from(false));
    snapshot.insert("busy".into(), Value::from(app.busy()));
    snapshot.insert(
        "modelLoading".into(),
        Value::from(*app.state.model_capabilities_busy.get()),
    );
    snapshot.insert(
        "modelSelection".into(),
        Value::from(app.state.model_selection_in_flight),
    );
    snapshot.insert(
        "focusTarget".into(),
        Value::from(app.state.intended_focus_target.id()),
    );
    snapshot.insert(
        "stdin".into(),
        Value::Object(StdinDebugState::default().fields()),
    );
    for (key, value) in extra {
        snapshot.insert(key, value);
    }
    snapshot
}

/// Records `event` on the input channel with the snapshot and `extra` fields. The snapshot is
/// built only when the channel is on.
pub fn trace_input(app: &App, event: &str, extra: Vec<(&str, Value)>) {
    trace(Channel::Input, event, || {
        let extra = extra
            .into_iter()
            .map(|(key, value)| (key.to_string(), value))
            .collect();
        input_debug_snapshot_with(app, extra)
    });
}

/// Runs the effects that are due, in the order the reference declares them.
pub fn effects(app: &mut App, cx: &mut Cx<App>) {
    let screen = *app.state.screen.get();

    // Leaving the theme picker cancels a pending live preview.
    if app.hooks.focus_routing.leave_theme_picker.due(screen) && screen != Screen::ThemePicker {
        cx.clear_timer_in(&mut app.state.theme_preview_timer);
    }

    if app.hooks.focus_routing.bump_composer.due(screen) {
        let previous = app.state.previous_screen;
        if previous != Screen::Main && screen == Screen::Main {
            app.state.composer_instance_key.update(|key| key + 1);
        }
        app.state.previous_screen = screen;
    }

    // In the reference the three effects below depend on the object `useFocusManager` returns,
    // which is a new one for every drawing: they run after each. So what Escape or Tab did to
    // the focus lasts for one drawing only, and the open screen has the keys again.
    let key = *app.state.composer_instance_key.get();
    let target = get_focus_target_for_screen(screen);
    app.state.intended_focus_target = target;
    if app.hooks.focus_routing.route_focus.due((screen, key)) {
        // Traced once for each screen; the reference repeats the record with every drawing
        // (DIVERGENCES.md, 49).
        trace_input(
            app,
            "focus_route",
            vec![("focusTarget", Value::from(target.id()))],
        );
    }
    app.focus.focus(target.id());

    let plan = app.state.plan_flow.get().kind();
    if screen == Screen::Main && (plan == "awaiting_action" || plan == "collecting_feedback") {
        // Both asks for input in the composer, which hosts the plan's questions.
        app.state.intended_focus_target = FocusTargetId::Composer;
        app.focus.focus(FocusTargetId::Composer.id());
    }

    if screen == Screen::Main && app.state.intended_input_mode == InputMode::ModelPicker {
        trace_input(
            app,
            "safety_recovery",
            vec![
                (
                    "reason",
                    Value::from("model-picker-closed-with-stale-input-mode"),
                ),
                ("restoredMode", Value::from("chat/input")),
                (
                    "restoredFocusTarget",
                    Value::from(FocusTargetId::Composer.id()),
                ),
            ],
        );
        app.state.intended_input_mode = InputMode::Chat;
        app.state.intended_focus_target = FocusTargetId::Composer;
        app.focus.focus(FocusTargetId::Composer.id());
    }
}

/// Gives the keys back to the composer, unless the model picker or a question is open.
///
/// Late results (a checked model, a finished run) end here, so they never close what the user
/// opened meanwhile.
pub fn return_to_chat_mode(app: &mut App, reason: &str) {
    if *app.state.screen.get() == Screen::ToolApproval {
        app.focus.focus(FocusTargetId::ToolApprovalPanel.id());
        return;
    }
    if app.state.model_picker_open {
        app.state.intended_input_mode = InputMode::ModelPicker;
        app.state.intended_focus_target = FocusTargetId::ModelPicker;
        trace_input(
            app,
            "model_picker_async_completion_preserved",
            vec![
                ("reason", Value::from(reason)),
                ("restoredMode", Value::from("model-picker")),
                ("restoredModelPickerOpen", Value::from(true)),
                (
                    "restoredFocusTarget",
                    Value::from(FocusTargetId::ModelPicker.id()),
                ),
            ],
        );
        app.focus.focus(FocusTargetId::ModelPicker.id());
        return;
    }
    app.state.intended_input_mode = InputMode::Chat;
    app.state.intended_focus_target = FocusTargetId::Composer;
    trace_input(
        app,
        "model_picker_close",
        vec![
            ("reason", Value::from(reason)),
            ("restoredMode", Value::from("chat/input")),
            ("restoredModelPickerOpen", Value::from(false)),
            ("restoredComposerEnabled", Value::from(true)),
            ("restoredInputLocked", Value::from(false)),
            (
                "restoredFocusTarget",
                Value::from(FocusTargetId::Composer.id()),
            ),
        ],
    );
    app.state.screen.set(Screen::Main);
    app.focus.focus(FocusTargetId::Composer.id());
}

/// Closes the update screen.
pub fn return_from_update_overlay(app: &mut App) {
    app.state.screen.set(Screen::Main);
    app.focus.focus(FocusTargetId::Composer.id());
}
