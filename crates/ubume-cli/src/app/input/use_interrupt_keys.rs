//! Port of `src/app/input/useInterruptKeys.ts`: global Ctrl key handling. Ctrl+C interrupts and
//! asks twice to exit; Ctrl+Q and Ctrl+L work here only where the composer is not on screen
//! (on the main screen the composer owns them).
//!
//! Ctrl+C does the first applicable thing:
//! 1. A second press while a run is still stopping quits at once.
//! 2. Stops the active run (the composer shows "stopping" until it has).
//! 3. Abandons a submission that is still being prepared.
//! 4. Clears a non-empty draft.
//! 5. Otherwise arms the exit: the composer shows "Press Ctrl+C again to exit" for
//!    [`EXIT_CONFIRM_WINDOW_MS`]; pressing again inside that window quits, and a press after
//!    it arms again.
//!
//! Every Ctrl+C pauses the prompt queue, so that nothing new starts by itself.
//! [`InterruptKeys::press`] decides what a press does and is pure; [`input`] carries it out.

use std::time::Duration;

use ubume_core::session::plan_flow::PlanFlowState;
use ubume_core::session::types::Screen;
use ubume_term::input::KeyInput;
use ubume_ui::chrome::composer::composer_model::InterruptHint;

use super::use_workbench_actions::handle_redraw;
use crate::app::App;
use crate::app::run::use_run_lifecycle::{handle_cancel, handle_quit, reset_composer};
use crate::runtime::event_loop::{Cx, TimerId};

/// How long the composer offers "Press Ctrl+C again to exit" before disarming.
pub const EXIT_CONFIRM_WINDOW_MS: u64 = 2000;

/// What these keys remember between presses.
#[derive(Default)]
pub struct InterruptKeys {
    /// The composer shows the exit hint exactly while the next Ctrl+C would quit.
    exit_armed: bool,
    exit_timer: Option<TimerId>,
    /// True from the first Ctrl+C on a run until that run has fully stopped.
    interrupt_cleanup: bool,
}

/// What a Ctrl+C does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Press {
    /// Quits.
    Quit,
    /// Stops the run under way.
    StopRun,
    /// Abandons the submission being prepared.
    AbandonSubmission,
    /// Clears the draft.
    ClearDraft,
    /// Asks for a second press to exit.
    ArmExit,
}

/// What Ctrl+C reads of the application.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PressFacts {
    /// A prompt or a shell command is running.
    pub run_active: bool,
    /// A submission is being prepared.
    pub submission: bool,
    /// The draft is not empty.
    pub has_draft: bool,
}

/// What a Ctrl+C does and whether it first disarms the exit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Decision {
    /// The exit confirmation is withdrawn before the press does anything else.
    pub disarm: bool,
    /// The press itself.
    pub press: Press,
}

impl InterruptKeys {
    /// Decides a press, and remembers what the next press needs to know.
    pub fn press(&mut self, facts: PressFacts) -> Decision {
        if self.interrupt_cleanup {
            return Decision {
                disarm: false,
                press: Press::Quit,
            };
        }
        let armed = self.exit_armed;
        let press = if facts.run_active {
            self.interrupt_cleanup = true;
            Press::StopRun
        } else if facts.submission {
            Press::AbandonSubmission
        } else if facts.has_draft {
            Press::ClearDraft
        } else if armed {
            Press::Quit
        } else {
            Press::ArmExit
        };
        Decision {
            disarm: true,
            press,
        }
    }

    /// Whether the composer is offering the exit.
    pub fn exit_armed(&self) -> bool {
        self.exit_armed
    }
}

/// One key, before any part of the screen sees it.
pub fn input(app: &mut App, cx: &mut Cx<App>, key: &KeyInput) {
    if !key.key.ctrl {
        return;
    }
    if key.input == "c" {
        handle_interrupt(app, cx);
        return;
    }
    let composer_hidden = *app.state.screen.get() != Screen::Main
        || matches!(
            app.state.plan_flow.get(),
            PlanFlowState::AwaitingAction { .. } | PlanFlowState::CollectingFeedback { .. }
        );
    if !composer_hidden {
        return;
    }
    match key.input.as_str() {
        "q" => handle_quit(app, cx),
        "l" => handle_redraw(app, cx),
        _ => {}
    }
}

/// Withdraws the offer to exit: its timer stops and the composer's hint goes.
fn disarm_exit(app: &mut App, cx: &mut Cx<App>) {
    cx.clear_timer_in(&mut app.screen.interrupts.exit_timer);
    if !app.screen.interrupts.exit_armed {
        return;
    }
    app.screen.interrupts.exit_armed = false;
    app.state.interrupt_hint.update(|hint| {
        if *hint == Some(InterruptHint::ConfirmExit) {
            None
        } else {
            *hint
        }
    });
}

/// Offers the exit for [`EXIT_CONFIRM_WINDOW_MS`].
fn arm_exit(app: &mut App, cx: &mut Cx<App>) {
    app.screen.interrupts.exit_armed = true;
    app.state
        .interrupt_hint
        .set(Some(InterruptHint::ConfirmExit));
    app.screen.interrupts.exit_timer = Some(cx.set_timeout(
        Duration::from_millis(EXIT_CONFIRM_WINDOW_MS),
        |app, cx| {
            // The timer has fired: it needs no clearing.
            app.screen.interrupts.exit_timer = None;
            disarm_exit(app, cx);
        },
    ));
}

/// Ctrl+C.
fn handle_interrupt(app: &mut App, cx: &mut Cx<App>) {
    app.state.prompt_queue.paused = true;
    let decision = app.screen.interrupts.press(PressFacts {
        run_active: app.state.active_run_id.is_some(),
        submission: app.state.submission,
        has_draft: !app.session.latest().input_value.is_empty(),
    });
    if decision.disarm {
        disarm_exit(app, cx);
    }
    match decision.press {
        Press::Quit => handle_quit(app, cx),
        Press::StopRun => {
            app.state.interrupt_hint.set(Some(InterruptHint::Stopping));
            handle_cancel(app, cx);
            // What cancelling set as the thing to wait for.
            let stopping = app.state.stopping.clone();
            stopping.then(cx, |app, _, ()| {
                app.screen.interrupts.interrupt_cleanup = false;
                app.state.interrupt_hint.set(None);
            });
        }
        Press::AbandonSubmission => app.state.pipeline_generation += 1,
        Press::ClearDraft => reset_composer(app, cx),
        Press::ArmExit => arm_exit(app, cx),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn idle() -> PressFacts {
        PressFacts {
            run_active: false,
            submission: false,
            has_draft: false,
        }
    }

    #[test]
    fn idle_presses_arm_the_exit_and_then_quit() {
        let mut keys = InterruptKeys::default();
        assert_eq!(keys.press(idle()).press, Press::ArmExit);
        // The caller arms it: the next press finds it armed.
        keys.exit_armed = true;
        assert_eq!(keys.press(idle()).press, Press::Quit);
    }

    #[test]
    fn a_run_is_stopped_first_and_a_second_press_while_it_stops_quits() {
        let mut keys = InterruptKeys::default();
        let busy = PressFacts {
            run_active: true,
            ..idle()
        };
        assert_eq!(
            keys.press(busy),
            Decision {
                disarm: true,
                press: Press::StopRun
            }
        );
        assert_eq!(
            keys.press(busy),
            Decision {
                disarm: false,
                press: Press::Quit
            }
        );
        keys.interrupt_cleanup = false;
        assert_eq!(keys.press(busy).press, Press::StopRun);
    }

    #[test]
    fn a_submission_comes_before_a_draft_and_a_draft_before_the_exit() {
        let mut keys = InterruptKeys::default();
        let both = PressFacts {
            submission: true,
            has_draft: true,
            ..idle()
        };
        assert_eq!(keys.press(both).press, Press::AbandonSubmission);
        let draft = PressFacts {
            has_draft: true,
            ..idle()
        };
        assert_eq!(keys.press(draft).press, Press::ClearDraft);
        // With an exit armed, a draft is still cleared first; the executor disarms the exit.
        keys.exit_armed = true;
        assert_eq!(keys.press(draft).press, Press::ClearDraft);
    }

    #[test]
    fn a_run_wins_over_everything_else() {
        let mut keys = InterruptKeys::default();
        let all = PressFacts {
            run_active: true,
            submission: true,
            has_draft: true,
        };
        assert_eq!(keys.press(all).press, Press::StopRun);
    }
}
