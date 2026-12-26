//! Port of `src/app/lifecycle/useTerminalUiState.ts`: tells the terminal layer which state the
//! conversation is in, so that it can judge whether a title or a mouse-mode change is safe
//! right now. This is functional state, not debug output.
//!
//! The reference calls `setTerminalControlUIState`, which writes the `terminal` /
//! `uiStateTransition` record and sets the title lifecycle state to the bare kind; the effect
//! then sets it to the kind with `:busy` or `:idle`. The port has no terminal-control module:
//! only the record is written here, and the title lifecycle state is set once, to what the
//! effect leaves it at.

use ubume_core::perf::render_debug;
use ubume_core::session::chat_lifecycle::ui_state_kind;
use ubume_core::terminal::terminal_title::set_terminal_title_lifecycle_state;
use ubume_json::{Object, Value};

use crate::app::App;
use crate::runtime::effects::Effect;
use crate::runtime::event_loop::Cx;

/// What only this module remembers: what its effect last ran for, and the state kind the
/// terminal layer was last told.
#[derive(Default)]
pub struct TerminalUiStateHook {
    published: Effect<(bool, &'static str)>,
    /// The kind of the last transition; the terminal layer starts at `IDLE`.
    control_kind: Option<&'static str>,
}

impl TerminalUiStateHook {
    /// Makes the changes to its own drawn state count. Returns whether anything changed.
    pub fn commit(&mut self) -> bool {
        false
    }
}

/// Runs the effects that are due, in the order the reference declares them.
pub fn effects(app: &mut App, _cx: &mut Cx<App>) {
    let kind = ui_state_kind(&app.session.get().ui_state);
    let busy = app.busy();
    if !app.hooks.terminal_ui_state.published.due((busy, kind)) {
        return;
    }
    let from = app.hooks.terminal_ui_state.control_kind.unwrap_or("IDLE");
    if from != kind {
        render_debug::trace_event("terminal", "uiStateTransition", || {
            let mut fields = Object::new();
            fields.insert("from".into(), Value::from(from));
            fields.insert("to".into(), Value::from(kind));
            fields
        });
        app.hooks.terminal_ui_state.control_kind = Some(kind);
    }
    set_terminal_title_lifecycle_state(&format!("{kind}{}", if busy { ":busy" } else { ":idle" }));
}
