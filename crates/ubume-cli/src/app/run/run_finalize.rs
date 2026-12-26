//! Port of `src/app/run/runFinalize.ts`: the pure parts of finishing a run
//! (`use_run_lifecycle::finalize_prompt_run`).

use ubume_core::session::app_session::RunOutcome;
use ubume_core::session::chat_lifecycle::extract_assistant_action_required;
use ubume_core::session::types::ResponsePresentation;
use ubume_text::js;
use ubume_text::sanitize::sanitize_terminal_output;

use super::prompt_run_prep::PromptRunLifecycle;

/// Sanitizes response text for display; absent text stays absent.
pub fn sanitize_response_text(text: Option<&str>) -> Option<String> {
    text.map(sanitize_terminal_output)
}

/// A final response split into what is shown and what the assistant asked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedFinalResponse {
    /// The shown text; `None` tells the reducer to keep the already-streamed text.
    pub content: Option<String>,
    /// A follow-up question the assistant asked the user.
    pub question: Option<String>,
}

/// Splits a completed response into displayed content and an optional follow-up question the
/// assistant asked the user.
///
/// Only non-empty completed responses are parsed, and only when the run asked for action
/// parsing (Codexa runs do not).
pub fn parse_final_response(
    status: RunOutcome,
    safe_response: Option<&str>,
    parse_action_required: bool,
) -> ParsedFinalResponse {
    let text = safe_response.filter(|text| !js::trim(text).is_empty());
    match text {
        Some(text) if status == RunOutcome::Completed && parse_action_required => {
            let parsed = extract_assistant_action_required(text);
            ParsedFinalResponse {
                content: Some(parsed.content),
                question: parsed.question,
            }
        }
        _ => ParsedFinalResponse {
            content: safe_response.map(str::to_string),
            question: None,
        },
    }
}

/// Whether the prompt queue should stop draining after this run: on any failure or
/// cancellation, when the assistant asked a question, and after a plan (which waits for the
/// user's review).
pub fn should_pause_queue_after_run(
    status: RunOutcome,
    question: Option<&str>,
    lifecycle: Option<&PromptRunLifecycle>,
) -> bool {
    status != RunOutcome::Completed
        || question.is_some_and(|question| !question.is_empty())
        || lifecycle.and_then(|lifecycle| lifecycle.response_presentation)
            == Some(ResponsePresentation::Plan)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn undefined_responses_stay_undefined_so_streamed_text_is_kept() {
        assert_eq!(sanitize_response_text(None), None);
        assert_eq!(
            sanitize_response_text(Some("plain")).as_deref(),
            Some("plain")
        );
    }

    #[test]
    fn only_non_empty_completed_responses_are_parsed_for_follow_up_questions() {
        let kept = |content: Option<&str>| ParsedFinalResponse {
            content: content.map(str::to_string),
            question: None,
        };
        assert_eq!(
            parse_final_response(RunOutcome::Failed, Some("text"), true),
            kept(Some("text"))
        );
        assert_eq!(
            parse_final_response(RunOutcome::Completed, None, true),
            kept(None)
        );
        assert_eq!(
            parse_final_response(RunOutcome::Completed, Some("  "), true),
            kept(Some("  "))
        );
        assert_eq!(
            parse_final_response(RunOutcome::Completed, Some("answer"), false),
            kept(Some("answer"))
        );
        assert_eq!(
            parse_final_response(RunOutcome::Completed, Some("answer"), true).content,
            Some("answer".to_string())
        );
    }

    #[test]
    fn the_queue_pauses_after_failures_questions_and_plans() {
        assert!(!should_pause_queue_after_run(
            RunOutcome::Completed,
            None,
            None
        ));
        assert!(should_pause_queue_after_run(RunOutcome::Failed, None, None));
        assert!(should_pause_queue_after_run(
            RunOutcome::Canceled,
            None,
            None
        ));
        assert!(should_pause_queue_after_run(
            RunOutcome::Completed,
            Some("Which file?"),
            None
        ));
        let plan = PromptRunLifecycle {
            response_presentation: Some(ResponsePresentation::Plan),
            ..PromptRunLifecycle::default()
        };
        assert!(should_pause_queue_after_run(
            RunOutcome::Completed,
            None,
            Some(&plan)
        ));
    }
}
