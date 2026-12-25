//! Port of `src/app/input/useAppInput.ts`: composer submission. Decides what Enter does with
//! the composer's text.
//!
//! [`handle_submit`] routes a submission through these steps, stopping at the first one that
//! consumes it (see [`submit_steps`](super::submit_steps)):
//!
//! 1. Direct commands: `/codexa`, `/perf`, the workbench views, `/send-now`, `/resume <id>`.
//! 2. The shell: `!command`.
//! 3. Slash commands, parsed by [`handle_command`](crate::commands::handler::handle_command)
//!    and applied by [`command_dispatch`](super::command_dispatch).
//! 4. Prompts: attachments are expanded, then the text is either an answer to the
//!    assistant's pending question, queued behind an active run, sent to Codexa, intercepted
//!    for outside-workspace paths, or started as a plan or a normal run.
//!
//! Submissions and slash commands never overlap: `submission` and the pipeline generation let
//! a cancel or `/clear` abandon a submission that is still waiting for attachments or for a
//! previous run.

use ubume_core::session::chat_lifecycle::build_follow_up_prompt;
use ubume_core::session::plan_flow::start_plan_generation;
use ubume_core::session::prompt_queue::queued_prompt;
use ubume_core::session::prompt_run_timing::create_prompt_run_timing;
use ubume_core::session::types::Screen;
use ubume_text::js;
use ubume_text::sanitize::sanitize_terminal_input;
use ubume_ui::input::pasted_content::select_image_attachments;

use super::submit_steps::{
    Route, SubmitContext, dismiss_transient, expand_prompt_attachments, handle_shell_submission,
    intercept_outside_workspace_paths, match_direct_command, queue_changed, route_prompt,
    route_slash_command, run_direct_command,
};
use crate::app::run::prompt_run_prep::PromptRunLifecycle;
use crate::app::run::use_plan_flow::run_plan_generation;
use crate::app::run::use_prompt_run::start_prompt_run;
use crate::app::run::use_run_lifecycle::reset_composer;
use crate::app::{App, Notice};
use crate::runtime::event_loop::Cx;
use ubume_core::session::app_session::SessionAction;

/// Enter: runs the command, or sends or queues the prompt.
pub fn handle_submit(app: &mut App, cx: &mut Cx<App>) {
    let submit_timing = create_prompt_run_timing(&*app.services.clock);
    ubume_core::perf::profiler::mark("submit");
    // The context is the frame Enter was pressed in, whatever happens while waiting.
    let context = SubmitContext::capture(app);
    if app.state.tool_approval_resolver.is_some()
        || *app.state.screen.get() == Screen::ToolApproval
        || app.state.submission
        || app.state.recovery
    {
        return;
    }
    let value = js::trim(&sanitize_terminal_input(&app.session.latest().input_value)).to_string();
    if value.is_empty() {
        return;
    }

    // ─── Commands ───────────────────────────────────────────────────────────────────────
    if let Some(command) = match_direct_command(&value) {
        run_direct_command(app, cx, command, &value, &context, submit_timing);
        return;
    }
    if value.starts_with('!') {
        handle_shell_submission(app, cx, &value, &context);
        return;
    }
    if route_slash_command(app, cx, &value) {
        return;
    }

    // ─── Prompts ────────────────────────────────────────────────────────────────────────
    let generation = app.state.pipeline_generation;
    let prompt = value.clone();
    expand_prompt_attachments(app, cx, &prompt, move |app, cx, provider_value| {
        let Some(provider_value) = provider_value else {
            return;
        };
        send_prompt(
            app,
            cx,
            &context,
            value,
            provider_value,
            generation,
            submit_timing,
        );
    });
}

/// What follows the expansion of the attachments: the prompt goes where its route says.
fn send_prompt(
    app: &mut App,
    cx: &mut Cx<App>,
    context: &SubmitContext,
    value: String,
    provider_value: String,
    generation: u64,
    submit_timing: ubume_core::session::prompt_run_timing::PromptRunTiming,
) {
    let images = select_image_attachments(&value, &app.state.image_attachments);
    let lifecycle = |images: Vec<_>| PromptRunLifecycle {
        submit_timing: Some(submit_timing),
        commit_prompt: true,
        image_attachments: images,
        ..PromptRunLifecycle::default()
    };
    let route = route_prompt(
        context,
        app.state.active_run_id.is_some(),
        generation == app.state.pipeline_generation,
    );
    match route {
        Route::AnswerLost => {
            app.append_event(
                Notice::Error,
                "Follow-up unavailable",
                "The original turn could not be found, so the answer could not be resumed.",
            );
            dismiss_transient(app);
        }
        Route::AnswerBusy | Route::Abandoned => {}
        Route::Answer { original, question } => {
            let follow_up = build_follow_up_prompt(&original, &question, &provider_value);
            // An answer is a prompt like any other: it passes the workspace boundary, and in
            // plan mode it goes to plan generation, never to a normal run.
            if !context.codexa
                && intercept_outside_workspace_paths(app, context, &value, &follow_up)
            {
                return;
            }
            if context.plan_mode && !context.codexa {
                let next = start_plan_generation(&follow_up, context.mode);
                app.state.plan_flow.set(next.clone());
                run_plan_generation(app, cx, next, &value, lifecycle(images));
                return;
            }
            start_prompt_run(app, cx, &value, &follow_up, lifecycle(images));
        }
        Route::Queue => {
            let item = queued_prompt(&value, &provider_value, &images, &*app.services.clock);
            app.state.prompt_queue.push(item);
            app.dispatch(SessionAction::PushHistory { value });
            reset_composer(app, cx);
            queue_changed(app, cx);
        }
        Route::Codexa => {
            start_prompt_run(
                app,
                cx,
                &value,
                &provider_value,
                PromptRunLifecycle {
                    parse_action_required: false,
                    ..lifecycle(images)
                },
            );
        }
        Route::Checked { plan } => {
            if intercept_outside_workspace_paths(app, context, &value, &provider_value) {
                return;
            }
            if plan {
                let next = start_plan_generation(&provider_value, context.mode);
                app.state.plan_flow.set(next.clone());
                run_plan_generation(app, cx, next, &value, lifecycle(images));
                return;
            }
            start_prompt_run(app, cx, &value, &provider_value, lifecycle(images));
        }
    }
}
