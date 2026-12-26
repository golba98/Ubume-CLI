//! What agents are told about other agents. References: `dsh-subagent` (`continuation.ts`,
//! `run-settlement.ts`) and `dsh-tool-subagent`.

use ubume_json::{Object, Value};
use ubume_text::js;

use crate::jobs::{JobOutcome, JobStatus};
use crate::message::{ContentBlock, Message, MessageSource, Role};
use crate::runtime::child::{ChildResult, StopReason};

fn message(content: Vec<ContentBlock>, source: &[(&str, &str)]) -> Message {
    let record: Object = source
        .iter()
        .map(|(key, value)| (key.to_string(), Value::from(*value)))
        .collect();
    Message::new(Role::User, content, MessageSource::Other(record))
}

/// What one agent sends another, as the receiver sees it.
pub fn agent_message(sender: &str, content: Vec<ContentBlock>) -> Message {
    let heading = ContentBlock::text(format!("Agent {sender} sent a message:"));
    message(
        [heading].into_iter().chain(content).collect(),
        &[
            ("kind", "agent-message"),
            ("form", "relay"),
            ("senderSessionId", sender),
        ],
    )
}

/// What a continuable child is told after its first task.
pub fn parent_prompt(parent: &str) -> String {
    let id = ubume_json::stringify(&Value::from(parent));
    format!(
        "Your parent agent id is {id}. Before you finish, send your result to that agent with \
         send_message({{ agent_id: {id}, message: \"<self-contained result>\" }}). The parent \
         shares your workspace but does not automatically receive your transcript, tool output, \
         or reasoning. Send earlier messages as well when a finding changes what the parent \
         should do next; sending a message does not end your turn."
    )
}

fn settlement_summary(child: &str, stop: StopReason) -> String {
    let what = match stop {
        StopReason::Completed => "finished and will do no further work unless you send it more.",
        StopReason::Aborted => "was stopped before it finished.",
        StopReason::MaxTokens => "ran out of room before it finished.",
        StopReason::Refusal => "declined the task.",
        StopReason::Error => "failed before it finished.",
    };
    format!("Background subagent {child} {what}")
}

/// What a parent is told when a continuable child has done all it is going to.
pub fn settlement_notice(
    child: &str,
    stop: StopReason,
    output: Option<Vec<ContentBlock>>,
) -> Message {
    let summary = settlement_summary(child, stop);
    let short = if js::utf16_len(&summary) <= 120 {
        summary.clone()
    } else {
        format!("{}…", js::slice(&summary, 0, 119))
    };
    let closing = match output {
        None => vec![ContentBlock::text("It left no closing message.")],
        Some(output) => [ContentBlock::text("Its closing message:")]
            .into_iter()
            .chain(output)
            .collect(),
    };
    message(
        [ContentBlock::text(summary)]
            .into_iter()
            .chain(closing)
            .collect(),
        &[
            ("kind", "subagent-settled"),
            ("form", "notice"),
            ("summary", &short),
            ("senderSessionId", child),
        ],
    )
}

/// The text blocks of `output`, joined.
pub fn final_text(output: &[ContentBlock]) -> String {
    let texts = output.iter().filter_map(|block| match block {
        ContentBlock::Text { text } => Some(text.as_str()),
        _ => None,
    });
    texts.collect()
}

/// What a call that waited for its child answers: the child's text, or why there is none.
pub fn foreground(result: &ChildResult) -> Result<String, String> {
    let headline = match result.stop {
        StopReason::Completed => return Ok(final_text(&result.output)),
        StopReason::Aborted => "subagent run was cancelled",
        StopReason::Error => "subagent run failed",
        StopReason::MaxTokens => "subagent run hit its token limit before finishing",
        StopReason::Refusal => "subagent declined the task",
    };
    let text = final_text(&result.output);
    Err(if text.is_empty() {
        headline.to_string()
    } else {
        format!("{headline}\nPartial output before the run ended:\n{text}")
    })
}

/// How the job of a one-shot child ended.
pub fn job_outcome(result: &ChildResult) -> JobOutcome {
    let (status, detail, output) = match result.stop {
        StopReason::Completed => (JobStatus::Completed, None, Some(final_text(&result.output))),
        StopReason::Aborted => (JobStatus::Killed, None, None),
        stop => (JobStatus::Failed, Some(stop.id().to_string()), None),
    };
    JobOutcome {
        status,
        detail,
        output,
    }
}
