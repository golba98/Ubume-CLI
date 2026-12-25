//! Port of `src/app/run/usePromptExecution.ts`: `!command` shell execution in the locked
//! workspace.
//!
//! A shell command is a run like a prompt: it holds the workspace execution lease, occupies
//! `app.state.active_run_id` (so Ctrl+C and queueing treat it as the active run), streams
//! batched output into a shell event, and finalizes that event when the process exits.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use ubume_core::process::command_runner::{
    CommandResult, CommandStatus, CommandStreamHandlers, ShellCommandOptions, run_shell_command,
    summarize_command_result,
};
use ubume_core::session::app_session::{SessionAction, ShellStream};
use ubume_core::session::chat_lifecycle::UiStateAction;
use ubume_core::session::types::{ShellEvent, TimelineEvent, ToolStatus};
use ubume_core::workspace::checkpoints::assert_file_recovery_ready;
use ubume_core::workspace::ownership::{OwnershipLease, acquire_ownership};
use ubume_core::workspace::workspace_guard::get_shell_workspace_guard_message;
use ubume_json::Tri;
use ubume_text::js;
use ubume_text::sanitize::{
    sanitize_terminal_input, sanitize_terminal_lines, sanitize_terminal_output,
};
use ubume_ui::input::focus::FocusTargetId;

use super::provider_run_session::latch_to_later;
use super::shell_line_batcher::{ShellLineBatcher, Stream};
use crate::app::{App, Notice};
use crate::runtime::event_loop::{Cx, TimerId};
use crate::runtime::later::Later;

/// Splits process output into sanitized display lines: on `\n`, with a `\r` before it
/// removed.
fn output_lines(text: &str) -> Vec<String> {
    let pieces: Vec<&str> = text.split('\n').collect();
    let last = pieces.len().saturating_sub(1);
    let lines: Vec<&str> = pieces
        .iter()
        .enumerate()
        .map(|(index, piece)| {
            if index < last {
                piece.strip_suffix('\r').unwrap_or(piece)
            } else {
                piece
            }
        })
        .collect();
    sanitize_terminal_lines(&lines)
}

/// The transcript event shown while a shell command runs.
fn running_shell_event(shell_id: i64, command: &str, start_time: f64) -> ShellEvent {
    ShellEvent {
        id: shell_id,
        created_at: start_time,
        command: command.to_string(),
        lines: Vec::new(),
        stderr_lines: Vec::new(),
        summary: Tri::Value(format!("Executing shell: {command}")),
        status: ToolStatus::Running,
        exit_code: None,
        duration_ms: None,
    }
}

/// The finished shell event, rebuilt from the process's complete output.
fn finished_shell_event(running: &ShellEvent, result: &CommandResult) -> ShellEvent {
    ShellEvent {
        lines: output_lines(&result.stdout),
        stderr_lines: output_lines(&result.stderr),
        summary: Tri::Value(sanitize_terminal_output(&summarize_command_result(
            &running.command,
            result,
        ))),
        status: if result.status == CommandStatus::Completed {
            ToolStatus::Completed
        } else {
            ToolStatus::Failed
        },
        exit_code: result.exit_code,
        duration_ms: Some(result.duration_ms),
        ..running.clone()
    }
}

/// The batched output of one shell command.
pub struct ShellOutput {
    shell_id: i64,
    batcher: ShellLineBatcher,
    timer: Option<TimerId>,
}

/// The output of the shell command under way, shared by its timers.
pub type SharedOutput = Rc<RefCell<ShellOutput>>;

/// Writes the pending lines to the transcript.
fn flush_output(app: &mut App, cx: &mut Cx<App>, output: &SharedOutput) {
    let (shell_id, batch, timer) = {
        let mut guard = output.borrow_mut();
        (guard.shell_id, guard.batcher.flush(), guard.timer.take())
    };
    if let Some(timer) = timer {
        cx.clear_timer(timer);
    }
    let Some(batch) = batch else {
        return;
    };
    if !batch.stdout.is_empty() {
        app.dispatch(SessionAction::UpdateShellLines {
            shell_id,
            stream: ShellStream::Stdout,
            lines: batch.stdout,
        });
    }
    if !batch.stderr.is_empty() {
        app.dispatch(SessionAction::UpdateShellLines {
            shell_id,
            stream: ShellStream::Stderr,
            lines: batch.stderr,
        });
    }
}

fn enqueue_output(
    app: &mut App,
    cx: &mut Cx<App>,
    output: &SharedOutput,
    stream: Stream,
    lines: Vec<String>,
) {
    let shell_id = output.borrow().shell_id;
    // Output that arrives after the command was canceled or finished is dropped.
    if app.state.active_run_id != Some(shell_id) {
        return;
    }
    let mut guard = output.borrow_mut();
    guard.batcher.enqueue(stream, lines, &*app.services.clock);
    if guard.timer.is_some() {
        return;
    }
    if let Some(deadline) = guard.batcher.next_deadline() {
        let delay = deadline.saturating_duration_since(app.services.clock.instant());
        let handle = Rc::clone(output);
        guard.timer = Some(cx.set_timeout(delay, move |app, cx| {
            handle.borrow_mut().timer = None;
            flush_output(app, cx, &handle);
        }));
    }
}

/// Runs `command` in the workspace shell. Commands that would write outside the workspace are
/// refused, and the command is dropped if a cancel, a run or a conversation switch happened
/// while the lease was being acquired. Settles once the command has started, or will not.
pub fn handle_shell_execute(app: &mut App, cx: &mut Cx<App>, command: &str) -> Later<App, ()> {
    let safe_command = js::trim(&sanitize_terminal_input(command)).to_string();
    if let Some(message) = get_shell_workspace_guard_message(
        &safe_command,
        &app.services.workspace_root,
        &app.derived.resolved_config.policy.writable_roots,
        &app.services.host,
    ) {
        app.append_event(Notice::Error, "Shell command blocked", &message);
        return Later::settled(());
    }

    let generation = app.state.pipeline_generation;
    let host = Arc::clone(&app.services.host);
    let root = app.services.workspace_root.clone();
    let lease = match acquire_ownership(&host, &root, "execution", &*app.services.clock) {
        Ok(lease) => lease,
        Err(error) => {
            app.append_event(Notice::Error, "Workspace busy", error.message());
            return Later::settled(());
        }
    };
    let lease = Rc::new(RefCell::new(Some(lease)));
    let started: Later<App, ()> = Later::new();
    let decided = started.clone();
    cx.spawn(
        "file-recovery-check",
        move || assert_file_recovery_ready(&host, &root, None),
        move |app, cx, ready| {
            let superseded = generation != app.state.pipeline_generation
                || app.state.active_run_id.is_some()
                || app.state.recovery;
            match ready {
                Err(message) => {
                    release(&lease);
                    app.append_event(Notice::Error, "Workspace busy", &message);
                }
                Ok(()) if superseded => release(&lease),
                Ok(()) => start_shell(app, cx, safe_command, lease),
            }
            decided.settle(cx, ());
        },
    );
    started
}

fn release(lease: &Rc<RefCell<Option<OwnershipLease>>>) {
    if let Some(mut lease) = lease.borrow_mut().take() {
        let _ = lease.release();
    }
}

/// Becomes the active run and starts the process.
fn start_shell(
    app: &mut App,
    cx: &mut Cx<App>,
    safe_command: String,
    lease: Rc<RefCell<Option<OwnershipLease>>>,
) {
    // --- Start: show the running event and become the active run.
    let shell_id = app.services.ids.create_event_id();
    let initial = running_shell_event(shell_id, &safe_command, app.services.clock.now_ms());
    app.dispatch(SessionAction::SetActiveEvents {
        events: vec![TimelineEvent::Shell(initial.clone())],
    });
    app.state.active_run_lifecycle = None;
    app.state.active_run_timing = None;
    app.state.active_run_id = Some(shell_id);
    app.state.active_turn_id = None;
    app.dispatch(SessionAction::UiAction(UiStateAction::ShellStarted {
        shell_id,
    }));

    // --- Stream: batch output lines into low-priority transcript updates.
    let output: SharedOutput = Rc::new(RefCell::new(ShellOutput {
        shell_id,
        batcher: ShellLineBatcher::new(),
        timer: None,
    }));
    app.hooks.plan_flow.shell = Some(Rc::clone(&output));
    let target = ShellTarget {
        shell_id,
        poster: cx.poster(),
    };
    let handlers = CommandStreamHandlers {
        on_stdout: Some(target.handler(Stream::Stdout)),
        on_stderr: Some(target.handler(Stream::Stderr)),
        on_process_lifecycle: None,
    };
    let options = ShellCommandOptions {
        cwd: app.services.workspace_root.clone(),
        ..ShellCommandOptions::default()
    };
    let runner = match run_shell_command(&safe_command, options, handlers, &app.services.host) {
        Ok(runner) => runner,
        Err(message) => {
            release(&lease);
            app.state.active_run_id = None;
            app.dispatch(SessionAction::UiAction(UiStateAction::DismissTransient {
                only_error: false,
            }));
            app.append_event(Notice::Error, "Shell command failed", &message);
            return;
        }
    };
    // The lease is held until the process has actually exited.
    let stopped = latch_to_later(app, cx, &runner.stopped());
    let process_stopped: Later<App, ()> = Later::new();
    let finished = process_stopped.clone();
    stopped.then(cx, move |_, cx, ()| {
        release(&lease);
        finished.settle(cx, ());
    });
    app.state.process_stopped = process_stopped.clone();
    app.state.stopping = process_stopped;
    let canceler = runner.canceler();
    let cleanup_output = Rc::clone(&output);
    app.state.cleanup = Some(Box::new(move |app, cx| {
        app.state.stopping = app.state.process_stopped.clone();
        let timer = {
            let mut guard = cleanup_output.borrow_mut();
            guard.batcher.cancel();
            guard.timer.take()
        };
        if let Some(timer) = timer {
            cx.clear_timer(timer);
        }
        canceler.cancel();
    }));

    // --- Finish: unless canceled meanwhile, replace the event with the result.
    cx.spawn(
        "shell-result",
        move || runner.wait(),
        move |app, cx, result| {
            if app.state.active_run_id != Some(shell_id) {
                return;
            }
            flush_output(app, cx, &output);
            app.state.active_run_id = None;
            app.state.cleanup = None;
            app.focus(FocusTargetId::Composer);
            app.dispatch(SessionAction::FinalizeShell {
                shell_id,
                final_event: finished_shell_event(&initial, &result),
            });
        },
    );
}

/// What the process's output threads hold: a way to hand lines to the application.
struct ShellTarget {
    shell_id: i64,
    poster: crate::runtime::event_loop::Poster<App>,
}

impl ShellTarget {
    /// The handler for one stream. The output itself stays on the application's thread, found
    /// again through the run's id.
    fn handler(&self, stream: Stream) -> ubume_core::process::command_runner::TextHandler {
        let poster = self.poster.clone();
        let shell_id = self.shell_id;
        Box::new(move |text: &str| {
            let lines = output_lines(text);
            if lines.is_empty() {
                return;
            }
            poster.post(move |app, cx| {
                let output = app
                    .hooks
                    .plan_flow
                    .shell
                    .clone()
                    .filter(|output| output.borrow().shell_id == shell_id);
                if let Some(output) = output {
                    enqueue_output(app, cx, &output, stream, lines);
                }
            });
        })
    }
}
