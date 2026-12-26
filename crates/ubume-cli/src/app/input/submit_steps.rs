//! Port of `src/app/input/submitSteps.ts`: the steps `handle_submit` runs for a composer
//! submission.
//!
//! Each step reads the application as it was when the submission started ([`SubmitContext`]),
//! as the reference's steps read the context of the render Enter was pressed in. A step that
//! may consume the submission says so, and `handle_submit` stops there. Every step that waits
//! (for files to be read, for the last run to stop) checks afterwards that the submission is
//! still wanted: [`AppState::pipeline_generation`](crate::app::state::app_state::AppState)
//! differs after a cancel or `/clear`.

use ubume_core::config::settings::{Mode, estimate_tokens};
use ubume_core::session::app_session::{SessionAction, find_user_prompt};
use ubume_core::session::chat_lifecycle::UiStateAction;
use ubume_core::session::prompt_run_timing::PromptRunTiming;
use ubume_core::session::types::{Screen, UiState};
use ubume_core::workspace::app_data::resolve_ubume_attachment_dir;
use ubume_core::workspace::attachments::is_image_file;
use ubume_core::workspace::conversation_store::ConversationMessageRole;
use ubume_core::workspace::workspace_files::expand_file_attachments;
use ubume_core::workspace::workspace_guard::{
    PathReferenceContext, find_outside_workspace_paths, format_skipped_dependency_path,
    get_prompt_workspace_guard_message,
};
use ubume_text::js;
use ubume_ui::input::pasted_content::{
    assert_attached_content, expand_pasted_content, select_image_attachments,
};
use ubume_ui::panels::attachment_import_panel::PendingImportFile;
use ubume_ui::panels::workbench_panel::WorkbenchView;

use super::command_dispatch::dispatch_command;
use super::use_workbench_actions::{handle_send_now, open_workbench};
use crate::app::conversation::use_active_conversation::save_workbench;
use crate::app::conversation::use_resume_flows::resume_conversation;
use crate::app::overlays::use_overlay_routing::open_settings_panel;
use crate::app::run::prompt_run_prep::PromptRunLifecycle;
use crate::app::run::use_prompt_execution::handle_shell_execute;
use crate::app::run::use_prompt_run::start_prompt_run;
use crate::app::run::use_run_lifecycle::reset_composer;
use crate::app::state::app_state::PendingImport;
use crate::app::{App, Notice};
use crate::commands::handler::{CommandContext, handle_command};
use crate::runtime::event_loop::Cx;
use ubume_core::config::settings::UserSettingValues;
use ubume_core::provider_launcher::types::ProviderId;

/// What `/codexa` says to an unknown action.
pub const CODEXA_HELP: &str = "/codexa settings · /codexa unload · /codexa replay. Experimental native model; no tools. Interactive exploration is not the frozen benchmark.";

/// What the submission reads of the application as it was when Enter was pressed.
#[derive(Debug, Clone)]
pub struct SubmitContext {
    /// A prompt or a shell command was running.
    pub busy: bool,
    /// The run state.
    pub ui_state: UiState,
    /// The prompt of the turn a question waits on, when the state is a question and the turn
    /// can be found.
    pub original_prompt: Option<String>,
    /// Plan mode was on.
    pub plan_mode: bool,
    /// The permission mode.
    pub mode: Mode,
    /// The active route is Codexa Native.
    pub codexa: bool,
    /// The policy lets files outside the workspace be imported.
    pub allow_external_file_import: bool,
    /// The configured attachments folder.
    pub attachment_dir: String,
    /// The folders prompts may name besides the workspace.
    pub allowed_roots: Vec<String>,
}

impl SubmitContext {
    /// The context of the frame on screen.
    pub fn capture(app: &App) -> SubmitContext {
        let ui_state = app.session.get().ui_state.clone();
        let original_prompt = match &ui_state {
            UiState::AwaitingUserAction { turn_id, .. } => {
                find_user_prompt(app.session.drawn_static_events(), *turn_id)
                    .or_else(|| find_user_prompt(app.session.drawn_active_events(), *turn_id))
                    .map(|event| event.prompt.clone())
            }
            _ => None,
        };
        let runtime = app.derived.runtime();
        SubmitContext {
            busy: app.busy(),
            ui_state,
            original_prompt,
            plan_mode: runtime.plan_mode,
            mode: runtime.mode,
            codexa: app
                .derived
                .active_provider()
                .is_some_and(|provider| provider.id == ProviderId::CodexaNative),
            allow_external_file_import: runtime.policy.allow_external_file_import,
            attachment_dir: runtime.policy.attachment_dir.clone(),
            allowed_roots: app.derived.resolved_config.policy.writable_roots.clone(),
        }
    }
}

/// The commands that bypass the slash-command parser.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DirectCommand {
    /// `/codexa [settings|unload|replay]`.
    Codexa,
    /// `/perf`.
    Perf,
    /// `/queue`, `/transcript`, `/diff` or `/rewind`.
    Workbench(WorkbenchView),
    /// `/send-now`.
    SendNow,
    /// `/resume <id>`, with the id.
    Resume(String),
}

/// Matches the commands that bypass the slash-command parser: `/codexa`, `/perf`, the
/// workbench views, `/send-now` and `/resume <id>`. `None` when `value` is not one of them.
pub fn match_direct_command(value: &str) -> Option<DirectCommand> {
    if value == "/codexa" || value.starts_with("/codexa ") {
        return Some(DirectCommand::Codexa);
    }
    if value == "/perf" {
        return Some(DirectCommand::Perf);
    }
    let view = match value {
        "/queue" => Some(WorkbenchView::Queue),
        "/transcript" => Some(WorkbenchView::Transcript),
        "/diff" => Some(WorkbenchView::Diff),
        "/rewind" => Some(WorkbenchView::Rewind),
        _ => None,
    };
    if let Some(view) = view {
        return Some(DirectCommand::Workbench(view));
    }
    if value == "/send-now" {
        return Some(DirectCommand::SendNow);
    }
    if let Some(id) = value.strip_prefix("/resume ") {
        return Some(DirectCommand::Resume(js::trim(id).to_string()));
    }
    None
}

/// Does what a direct command asks.
pub fn run_direct_command(
    app: &mut App,
    cx: &mut Cx<App>,
    command: DirectCommand,
    value: &str,
    context: &SubmitContext,
    submit_timing: PromptRunTiming,
) {
    match command {
        DirectCommand::Codexa => handle_codexa_command(app, cx, value, context, submit_timing),
        DirectCommand::Perf => {
            let summary = match ubume_core::perf::profiler::session() {
                Some(session) => ubume_core::perf::profiler::build_summary(&session),
                None => "No perf data recorded yet. Set UBUME_PERF=1 and send a prompt first."
                    .to_string(),
            };
            app.append_event(Notice::System, "Perf report", &summary);
            app.dispatch(SessionAction::PushHistory {
                value: value.to_string(),
            });
            reset_composer(app, cx);
        }
        DirectCommand::Workbench(view) => {
            reset_composer(app, cx);
            open_workbench(app, cx, view);
        }
        DirectCommand::SendNow => {
            reset_composer(app, cx);
            handle_send_now(app, cx);
        }
        DirectCommand::Resume(id) => {
            if !context.busy {
                reset_composer(app, cx);
                resume_conversation(app, cx, &id);
            }
        }
    }
}

/// `/codexa [settings|unload|replay]`: controls for the experimental Codexa native model.
/// Only available while Codexa is the active route and idle.
fn handle_codexa_command(
    app: &mut App,
    cx: &mut Cx<App>,
    value: &str,
    context: &SubmitContext,
    submit_timing: PromptRunTiming,
) {
    reset_composer(app, cx);
    if !context.codexa {
        app.append_event(
            Notice::Error,
            "Codexa",
            "Select Codexa Native first using /providers and /model.",
        );
        return;
    }
    if context.busy {
        app.append_event(
            Notice::System,
            "Codexa",
            "Cancel or finish the current response first.",
        );
        return;
    }
    match js::trim(&value["/codexa".len()..]) {
        "settings" => open_settings_panel(app, cx),
        "unload" => {
            let stopped = app.services.registry.codexa_native().unload(None);
            cx.spawn(
                "codexa-unload",
                move || stopped.wait(),
                |app, _, ()| {
                    app.append_event(
                        Notice::System,
                        "Codexa",
                        "Model unloaded; the next message reloads the selected checkpoint.",
                    );
                },
            );
        }
        "replay" => replay_last_prompt(app, cx, submit_timing),
        _ => app.append_event(Notice::System, "Codexa", CODEXA_HELP),
    }
}

/// Re-runs the last prompt against the raw model outputs that preceded it.
fn replay_last_prompt(app: &mut App, cx: &mut Cx<App>, submit_timing: PromptRunTiming) {
    let messages = app
        .state
        .active_conversation
        .as_ref()
        .map(|record| record.messages.clone())
        .unwrap_or_default();
    let Some(index) = messages
        .iter()
        .rposition(|message| message.role == ConversationMessageRole::User)
    else {
        app.append_event(
            Notice::Error,
            "Codexa",
            "There is no previous user prompt to replay.",
        );
        return;
    };
    let last = &messages[index];
    let prompt = last
        .submitted_content
        .clone()
        .unwrap_or_else(|| last.content.clone());
    let history = messages[..index]
        .iter()
        .map(|message| {
            let mut message = message.clone();
            if let Some(metadata) = &message.generation_metadata {
                message.content = metadata.raw_output.clone();
            }
            message
        })
        .collect();
    start_prompt_run(
        app,
        cx,
        &prompt,
        &prompt,
        PromptRunLifecycle {
            submit_timing: Some(submit_timing),
            commit_prompt: true,
            parse_action_required: false,
            history_override: Some(history),
            ..PromptRunLifecycle::default()
        },
    );
}

/// `!command` runs in the workspace shell. It waits for a previous run to stop, and is dropped
/// if the submission was canceled meanwhile.
pub fn handle_shell_submission(
    app: &mut App,
    cx: &mut Cx<App>,
    value: &str,
    context: &SubmitContext,
) {
    if context.busy {
        return;
    }
    let shell_command = js::trim(js::slice(value, 1, js::utf16_len(value) as i64)).to_string();
    if shell_command.is_empty() {
        return;
    }
    app.state.submission = true;
    let generation = app.state.pipeline_generation;
    let value = value.to_string();
    let stopping = app.state.stopping.clone();
    stopping.then(cx, move |app, cx, ()| {
        let wanted =
            generation == app.state.pipeline_generation && app.state.active_run_id.is_none();
        if !wanted {
            app.state.submission = false;
            return;
        }
        app.dispatch(SessionAction::PushHistory { value });
        reset_composer(app, cx);
        // The submission lasts until the command has started and is the active run.
        let started = handle_shell_execute(app, cx, &shell_command);
        started.then(cx, |app, _, ()| app.state.submission = false);
    });
}

/// Parses `/` and `?` commands. Returns whether `value` was one: then the composer is cleared
/// (commands never enter prompt history) and the command applied.
pub fn route_slash_command(app: &mut App, cx: &mut Cx<App>, value: &str) -> bool {
    let provider_label = app.derived.active_provider().map_or_else(
        || "OpenAI".to_string(),
        |provider| provider.display_name.clone(),
    );
    let route_status = crate::app::providers::route_status::route_status_message(app);
    let tokens = estimate_tokens(usize::try_from(*app.state.conversation_chars.get()).unwrap_or(0));
    let result = {
        let context = CommandContext {
            config: &app.derived.layered_config,
            runtime: &app.derived.layered_config.runtime,
            resolved_runtime: &app.derived.resolved_config,
            settings: UserSettingValues {
                workspace_display_mode: *app.state.workspace_display_mode.get(),
                terminal_title_mode: *app.state.terminal_title_mode.get(),
                show_busy_loader: *app.state.show_busy_loader.get(),
            },
            workspace: &app.services.workspace_command_context,
            tokens_used: Some(tokens as f64),
            route_model_id: &app.derived.active_route.model_id,
            model_capabilities: app.derived.route_models.capabilities.as_ref(),
            route_status_message: Some(&route_status),
            active_route_provider_label: Some(&provider_label),
            project_instructions: Some(&app.services.project_instructions),
        };
        handle_command(value, &context)
    };
    let Some(result) = result else {
        return false;
    };
    reset_composer(app, cx);
    dispatch_command(app, cx, &result);
    true
}

/// What happens to a prompt once its attachments are expanded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Route {
    /// The answer to a question the assistant asked: the original turn could not be found.
    AnswerLost,
    /// The answer to a question, while a run is going: nothing happens.
    AnswerBusy,
    /// The answer to a question: the turn resumes.
    Answer {
        /// The prompt that started the turn.
        original: String,
        /// The question that was asked.
        question: String,
    },
    /// A cancel or `/clear` came while the attachments were read.
    Abandoned,
    /// A run is going: the prompt waits in the queue.
    Queue,
    /// Codexa is conversational only: no workspace checks, no action parsing.
    Codexa,
    /// Check for paths outside the workspace, then plan or run.
    Checked {
        /// Plan mode is on.
        plan: bool,
    },
}

/// Decides what a prompt does, in the reference's order. `run_active` and
/// `generation_unchanged` are read once the attachments are expanded.
pub fn route_prompt(
    context: &SubmitContext,
    run_active: bool,
    generation_unchanged: bool,
) -> Route {
    // An answer to the assistant's pending question resumes that turn.
    if let UiState::AwaitingUserAction { question, .. } = &context.ui_state {
        let Some(original) = &context.original_prompt else {
            return Route::AnswerLost;
        };
        if context.busy {
            return Route::AnswerBusy;
        }
        return Route::Answer {
            original: original.clone(),
            question: question.clone(),
        };
    }
    if !generation_unchanged {
        return Route::Abandoned;
    }
    if run_active {
        return Route::Queue;
    }
    if context.codexa {
        return Route::Codexa;
    }
    Route::Checked {
        plan: context.plan_mode,
    }
}

/// Expands pasted-content and file-attachment placeholders into the text sent to the
/// provider, and checks every attached image still exists. `done` gets that text, or `None`
/// (after the reason was reported) when the prompt cannot be sent, or when the submission was
/// canceled while attachments were being read.
pub fn expand_prompt_attachments(
    app: &mut App,
    cx: &mut Cx<App>,
    value: &str,
    done: impl FnOnce(&mut App, &mut Cx<App>, Option<String>) + 'static,
) {
    app.state.submission = true;
    let generation = app.state.pipeline_generation;
    if let Err(message) = assert_attached_content(
        value,
        &app.state.pasted_contents,
        &app.state.image_attachments,
        &file_registry(app),
    ) {
        refuse(app, cx, &message, done);
        return;
    }
    let expanded = expand_pasted_content(value, &app.state.pasted_contents);
    let files = app.state.file_attachments.clone();
    let root = app.services.workspace_root.clone();
    let flavor = app.services.host.flavor();
    let value = value.to_string();
    cx.spawn(
        "expand-attachments",
        move || expand_file_attachments(&expanded, &files, &root, flavor),
        move |app, cx, expanded| {
            let provider_value = match expanded {
                Ok(text) => text,
                Err(message) => return refuse(app, cx, &message, done),
            };
            for attachment in select_image_attachments(&value, &app.state.image_attachments) {
                if !std::path::Path::new(&attachment.path).exists() {
                    let message = format!("Image attachment is missing: {}", attachment.name);
                    return refuse(app, cx, &message, done);
                }
            }
            if generation != app.state.pipeline_generation {
                app.state.submission = false;
                done(app, cx, None);
                return;
            }
            let stopping = app.state.stopping.clone();
            stopping.then(cx, move |app, cx, ()| {
                app.state.submission = false;
                done(app, cx, Some(provider_value));
            });
        },
    );
}

/// The file attachments by chip, for checks that look only at the chips.
fn file_registry(app: &App) -> indexmap::IndexMap<String, ()> {
    app.state
        .file_attachments
        .iter()
        .map(|(token, _)| (token.clone(), ()))
        .collect()
}

/// Reports why the prompt cannot be sent and ends the submission.
fn refuse(
    app: &mut App,
    cx: &mut Cx<App>,
    message: &str,
    done: impl FnOnce(&mut App, &mut Cx<App>, Option<String>),
) {
    app.append_event(Notice::Error, "Prompt unavailable", message);
    app.state.submission = false;
    done(app, cx, None);
}

/// Handles paths outside the workspace that the prompt mentions.
///
/// Skipped dependency sources are reported. When outside paths remain, the prompt either goes
/// to the import-confirmation panel (if external imports are allowed) or is blocked by the
/// workspace guard. Returns whether the prompt must not be started now.
pub fn intercept_outside_workspace_paths(
    app: &mut App,
    context: &SubmitContext,
    value: &str,
    provider_value: &str,
) -> bool {
    let found = find_outside_workspace_paths(
        provider_value,
        &app.services.workspace_root,
        &context.allowed_roots,
        PathReferenceContext::Prompt,
        &app.services.host,
    );
    for skipped in &found.skipped_external_paths {
        app.append_event(
            Notice::System,
            "Dependency skipped",
            &format!(
                "Skipped external dependency source: {}",
                format_skipped_dependency_path(skipped)
            ),
        );
    }
    if found.violations.is_empty() {
        return false;
    }
    let flavor = app.services.host.flavor();
    if context.allow_external_file_import {
        let files = found
            .violations
            .iter()
            .map(|violation| PendingImportFile {
                src_path: violation.normalized_path.clone(),
                raw_path: violation.raw_path.clone(),
                dest_filename: flavor
                    .basename(&violation.normalized_path, None)
                    .to_string(),
                is_image: is_image_file(&violation.normalized_path, flavor),
            })
            .collect();
        app.state.pending_import.set(Some(PendingImport {
            prompt: value.to_string(),
            provider_prompt: provider_value.to_string(),
            files,
            attachments_dir: resolve_ubume_attachment_dir(
                &app.services.host,
                &app.services.workspace_root,
                &context.attachment_dir,
            ),
        }));
        app.state.screen.set(Screen::ImportConfirmation);
        return true;
    }
    if let Some(message) = get_prompt_workspace_guard_message(
        provider_value,
        &app.services.workspace_root,
        &context.allowed_roots,
        &app.services.host,
    ) {
        app.append_event(Notice::Error, "Workspace boundary", &message);
        return true;
    }
    false
}

/// Saves the workbench and tells it the queue changed: what follows every change to the queue.
pub fn queue_changed(app: &mut App, cx: &mut Cx<App>) {
    save_workbench(app, cx);
    app.bump_workbench();
}

/// The dismissal of a question or an error whose turn is gone.
pub fn dismiss_transient(app: &mut App) {
    app.dispatch(SessionAction::UiAction(UiStateAction::DismissTransient {
        only_error: false,
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn context() -> SubmitContext {
        SubmitContext {
            busy: false,
            ui_state: UiState::Idle,
            original_prompt: None,
            plan_mode: false,
            mode: Mode::Suggest,
            codexa: false,
            allow_external_file_import: true,
            attachment_dir: "attachments".to_string(),
            allowed_roots: Vec::new(),
        }
    }

    #[test]
    fn direct_commands_match_only_exactly() {
        assert_eq!(match_direct_command("/codexa"), Some(DirectCommand::Codexa));
        assert_eq!(
            match_direct_command("/codexa unload"),
            Some(DirectCommand::Codexa)
        );
        assert_eq!(match_direct_command("/codexafoo"), None);
        assert_eq!(match_direct_command("/perf"), Some(DirectCommand::Perf));
        assert_eq!(match_direct_command("/perf now"), None);
        assert_eq!(
            match_direct_command("/queue"),
            Some(DirectCommand::Workbench(WorkbenchView::Queue))
        );
        assert_eq!(
            match_direct_command("/transcript"),
            Some(DirectCommand::Workbench(WorkbenchView::Transcript))
        );
        assert_eq!(
            match_direct_command("/diff"),
            Some(DirectCommand::Workbench(WorkbenchView::Diff))
        );
        assert_eq!(
            match_direct_command("/rewind"),
            Some(DirectCommand::Workbench(WorkbenchView::Rewind))
        );
        assert_eq!(match_direct_command("/queue x"), None);
        assert_eq!(
            match_direct_command("/send-now"),
            Some(DirectCommand::SendNow)
        );
        assert_eq!(match_direct_command("/send-now x"), None);
        assert_eq!(match_direct_command("/model x"), None);
        assert_eq!(match_direct_command("hello"), None);
    }

    #[test]
    fn resume_takes_the_trimmed_id() {
        assert_eq!(
            match_direct_command("/resume  chat_abc "),
            Some(DirectCommand::Resume("chat_abc".to_string()))
        );
        // The trimmed value never ends in a space, so a bare `/resume` is the parser's.
        assert_eq!(match_direct_command("/resume"), None);
        assert_eq!(
            match_direct_command("/resume \u{a0}"),
            Some(DirectCommand::Resume(String::new()))
        );
    }

    #[test]
    fn a_plain_prompt_is_checked_and_planned_when_plan_mode_is_on() {
        assert_eq!(
            route_prompt(&context(), false, true),
            Route::Checked { plan: false }
        );
        let planning = SubmitContext {
            plan_mode: true,
            ..context()
        };
        assert_eq!(
            route_prompt(&planning, false, true),
            Route::Checked { plan: true }
        );
    }

    #[test]
    fn a_prompt_during_a_run_waits_in_the_queue_and_one_after_a_cancel_is_dropped() {
        assert_eq!(route_prompt(&context(), true, true), Route::Queue);
        assert_eq!(route_prompt(&context(), true, false), Route::Abandoned);
        assert_eq!(route_prompt(&context(), false, false), Route::Abandoned);
    }

    #[test]
    fn codexa_skips_the_workspace_checks_and_a_queued_prompt_comes_first() {
        let codexa = SubmitContext {
            codexa: true,
            plan_mode: true,
            ..context()
        };
        assert_eq!(route_prompt(&codexa, false, true), Route::Codexa);
        assert_eq!(route_prompt(&codexa, true, true), Route::Queue);
    }

    #[test]
    fn an_answer_resumes_its_turn_whatever_the_generation() {
        let waiting = SubmitContext {
            ui_state: UiState::AwaitingUserAction {
                turn_id: 4,
                question: "Which file?".to_string(),
            },
            original_prompt: Some("fix it".to_string()),
            ..context()
        };
        let answer = Route::Answer {
            original: "fix it".to_string(),
            question: "Which file?".to_string(),
        };
        assert_eq!(route_prompt(&waiting, false, true), answer);
        // The generation is not looked at for an answer, nor is a run in progress.
        assert_eq!(route_prompt(&waiting, true, false), answer);
        let lost = SubmitContext {
            original_prompt: None,
            ..waiting.clone()
        };
        assert_eq!(route_prompt(&lost, false, true), Route::AnswerLost);
        let busy = SubmitContext {
            busy: true,
            ..waiting
        };
        assert_eq!(route_prompt(&busy, false, true), Route::AnswerBusy);
    }
}
