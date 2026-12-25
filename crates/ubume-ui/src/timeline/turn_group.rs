//! A turn's render phase, derived from its run status and the session's UI state, and the
//! turn opacity and run phase types the transcript builders share.

use ubume_core::session::types::{AssistantEvent, RunEvent, RunStatus, UiState};
use ubume_text::js;

pub use super::measure::cards::{TurnOpacity, TurnRunPhase};

/// Where a turn's run is for this render: `None` without a run, `Final` once the run has
/// finished, otherwise what the UI state says about this turn (responding is `Streaming`, an
/// answer on screen is `Final`, thinking is `Thinking`). When the UI state is about another
/// turn, a turn with reply text is `Streaming` and one without is `Thinking`.
///
/// While the answer is visible this reports `Final` although the run is still running, so
/// decisions that must not change a live run's height (such as compacting action bursts)
/// look at the run status instead of this phase.
pub fn resolve_turn_run_phase(
    run: Option<&RunEvent>,
    assistant: Option<&AssistantEvent>,
    ui_state: &UiState,
    turn_id: i64,
) -> TurnRunPhase {
    let Some(run) = run else {
        return TurnRunPhase::None;
    };
    if run.status != RunStatus::Running {
        return TurnRunPhase::Final;
    }
    match ui_state {
        UiState::Responding {
            turn_id: state_turn,
        } if *state_turn == turn_id => {
            return TurnRunPhase::Streaming;
        }
        UiState::AnswerVisible {
            turn_id: state_turn,
        } if *state_turn == turn_id => {
            return TurnRunPhase::Final;
        }
        UiState::Thinking {
            turn_id: state_turn,
        } if *state_turn == turn_id => {
            return TurnRunPhase::Thinking;
        }
        _ => {}
    }
    // Fallback while the UI state is about another turn: never leave a turn blank or stale.
    let content = assistant
        .map(AssistantEvent::full_content)
        .unwrap_or_default();
    if js::trim(&content).is_empty() {
        TurnRunPhase::Thinking
    } else {
        TurnRunPhase::Streaming
    }
}
