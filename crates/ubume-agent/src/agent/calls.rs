//! The tool calls of one answer. References: `dsh-agent-loop` (`executeToolCalls`), `dsh-tools`
//! (the scheduler), `dsh-tool-call-timeout-policy` and `dsh-session-checkpoint-policy`.
//!
//! Calls that only look at things run next to each other; every other call waits for those
//! before it and holds back those after it. Before a call runs, Ubume decides about it, and the
//! person when Ubume says so. Results enter the log in the order the model made the calls.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::mpsc;
use std::thread;

use ubume_core::computer_use::browser::tools::safe_browser_url;
use ubume_core::session::tool_details::{ToolDetails, ToolKind, output_tail};
use ubume_core::{CancelToken, Latch};
use ubume_json::{Object, Value};
use ubume_text::js;

use super::inbox::Target;
use super::turn::Turn;
use super::{Agent, Decision};
use crate::context::spill;
use crate::event::{NewEvent, step_data};
use crate::message::{ContentBlock, Message};
use crate::sandbox::ApprovalOutcome;
use crate::server::projection::MAX_TOOL_TEXT;
use crate::session::SessionError;
use crate::tool::schema::violations;
use crate::tool::{Tool, ToolCall, ToolError, ToolOutput};

/// How many calls run at once at most.
const MAX_PARALLEL: usize = 10;

/// `filePathFromExecution`: the tools whose `file_path`, trimmed, says that the model works on a
/// file, so that the instructions for its folder apply.
const FILE_TOOLS: [&str; 3] = ["read", "write", "edit"];

/// The most changed files one call reports.
const MAX_CHANGES: usize = 20;

/// The kind of action a call is and what it acts on, as far as the arguments say. Read here,
/// where they are all still there.
fn call_details(name: &str, arguments: &Value) -> ToolDetails {
    let (kind, key) = match name {
        "bash" | "pwsh" => (ToolKind::Command, None),
        "read" | "read_image" => (ToolKind::Read, Some("file_path")),
        "write" => (ToolKind::Write, Some("file_path")),
        "edit" => (ToolKind::Edit, Some("file_path")),
        "str_replace_editor" => match arguments["command"].as_str() {
            Some("view") => (ToolKind::Read, Some("path")),
            Some("create") => (ToolKind::Create, Some("path")),
            _ => (ToolKind::Edit, Some("path")),
        },
        "glob" => (ToolKind::List, Some("pattern")),
        "grep" => (ToolKind::Search, Some("pattern")),
        "subagent" | "subagent_fork" => (ToolKind::Agent, Some("description")),
        "send_message" | "interrupt_agent" => (ToolKind::Agent, Some("agent_id")),
        "browser_open" | "browser_navigate" => (ToolKind::Fetch, Some("url")),
        _ => (ToolKind::Tool, None),
    };
    let target = key.and_then(|key| arguments[key].as_str()).map(|target| {
        // Tokens in links must not reach the saved chat.
        let target = match kind {
            ToolKind::Fetch => safe_browser_url(target),
            _ => target.to_string(),
        };
        js::slice(&target, 0, MAX_TOOL_TEXT as i64).to_string()
    });
    ToolDetails::new(kind, target)
}

/// Keeps the end of a result that Ubume gets only the start of: that is where a failure shows.
/// A tool that knows what its output is, without the notes around it, has said so already.
fn bound_details(output: &mut ToolOutput) {
    let text: String = output
        .content
        .iter()
        .filter_map(|block| match block {
            ContentBlock::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    // A browser result is shown as its summary, so its text is not to be shown at all.
    let summarized = output
        .meta
        .as_ref()
        .is_some_and(|meta| meta.get("browserSummary").is_some());
    let cut = !summarized && js::utf16_len(&text) > MAX_TOOL_TEXT;
    let tail = output.details.output_tail.take();
    output.details.output_tail = cut.then(|| tail.unwrap_or_else(|| output_tail(&text)));
    output.details.changes.truncate(MAX_CHANGES);
}

/// A call as the model made it.
pub(super) struct Call {
    id: String,
    name: String,
    /// The arguments as written.
    raw: String,
    arguments: Value,
}

impl Call {
    pub fn new(id: &str, name: &str, raw: &str) -> Call {
        let arguments = if raw.is_empty() {
            Value::Object(Object::new())
        } else {
            ubume_json::parse(raw).unwrap_or_else(|_| raw.into())
        };
        Call {
            id: id.to_string(),
            name: name.to_string(),
            raw: raw.to_string(),
            arguments,
        }
    }
}

/// What became of a call.
struct Outcome {
    output: ToolOutput,
    /// Set when it failed: the name and code of the failure, where it has them.
    failed: Option<Option<(&'static str, &'static str)>>,
    /// Whether the result is complete as it is: the call never got as far as a tool.
    is_final: bool,
}

impl Outcome {
    fn failure(error: ToolError) -> Outcome {
        Outcome {
            output: ToolOutput::text(format!("Error: {}", error.message)),
            failed: Some(error.info),
            is_final: false,
        }
    }

    fn final_failure(message: impl Into<String>) -> Outcome {
        Outcome {
            is_final: true,
            ..Outcome::failure(ToolError::new(message))
        }
    }

    /// The call was cancelled before a tool saw it.
    fn not_started() -> Outcome {
        Outcome::failure(ToolError::with_info(
            "AbortError",
            "ABORTED_BEFORE_DISPATCH",
            "tool call aborted before dispatch",
        ))
    }

    /// The call was cancelled while the tool ran. What it did stays done; the messages it left
    /// for the model are still given to it.
    fn aborted(contexts: Vec<Message>) -> Outcome {
        let error = ToolError::with_info("AbortError", "ABORTED", "tool call aborted");
        let mut outcome = Outcome::failure(error);
        outcome.output.contexts = contexts;
        outcome
    }
}

/// Cancels a call when its turn is cancelled or its time is up.
struct Deadline {
    token: CancelToken,
    turn: CancelToken,
    callback: ubume_core::cancel::CallbackId,
    /// Set when the call has ended.
    ended: Latch,
}

impl Deadline {
    fn new(turn: &CancelToken) -> Deadline {
        let token = CancelToken::new();
        let inner = token.clone();
        Deadline {
            token,
            turn: turn.clone(),
            callback: turn.on_cancel(move || inner.cancel()),
            ended: Latch::new(),
        }
    }
}

impl Drop for Deadline {
    fn drop(&mut self) {
        self.ended.set();
        self.turn.remove(self.callback);
    }
}

/// Runs a tool. A tool that breaks fails its call, not the session.
fn guarded(
    tool: &dyn Tool,
    arguments: &Object,
    call: &ToolCall<'_>,
) -> Result<ToolOutput, ToolError> {
    catch_unwind(AssertUnwindSafe(|| tool.execute(arguments, call)))
        .unwrap_or_else(|_| Err(ToolError::new("the tool failed unexpectedly")))
}

impl Agent {
    fn runs_in_parallel(&self, call: &Call) -> bool {
        let tool = self.tools.get(&call.name);
        let arguments = call.arguments.as_object();
        tool.zip(arguments)
            .is_some_and(|(tool, arguments)| tool.runs_in_parallel(arguments))
    }

    /// Everything that is decided before a call may run; Some when it may not.
    fn admit(&self, call: &Call, cancel: &CancelToken) -> Option<Outcome> {
        if cancel.is_cancelled() {
            return Some(Outcome {
                is_final: true,
                ..Outcome::not_started()
            });
        }
        let session = self.id();
        let (id, name) = (&call.id, &call.name);
        let decision = self
            .front
            .decide(session, id, name, &call.arguments, cancel);
        let refusal = match decision {
            Err(_) if cancel.is_cancelled() => return Some(Outcome::not_started()),
            Err(message) => return Some(Outcome::final_failure(message)),
            Ok(Decision::Allow) => None,
            Ok(Decision::Deny(reason)) => Some(reason),
            Ok(Decision::Ask(reason)) => {
                let approver = &self.context.approver;
                match approver.request(session, name, id, reason.as_deref(), cancel) {
                    ApprovalOutcome::AllowedOnce => None,
                    ApprovalOutcome::Rejected => Some(format!("the user rejected tool \"{name}\"")),
                    ApprovalOutcome::Cancelled if cancel.is_cancelled() => {
                        return Some(Outcome::not_started());
                    }
                    ApprovalOutcome::Cancelled => {
                        Some(format!("approval for tool \"{name}\" was cancelled"))
                    }
                    ApprovalOutcome::Unavailable => Some(format!(
                        "tool \"{name}\" requires approval, but no approval channel is available"
                    )),
                }
            }
        };
        let refuses = || {
            let mut companions = self.companions.iter();
            companions.find_map(|companion| companion.refuses(self, name))
        };
        if let Some(reason) = refusal.or_else(refuses) {
            return Some(Outcome::failure(ToolError::new(reason)));
        }
        cancel.is_cancelled().then(Outcome::not_started)
    }

    /// Runs a call that was admitted. The log is on disk before anything happens, so a session
    /// that is read back knows of every call that may have had an effect.
    fn dispatch(&self, call: &Call, cancel: &CancelToken) -> Outcome {
        if let Err(error) = self.session.flush() {
            return Outcome::final_failure(error.to_string());
        }
        if cancel.is_cancelled() {
            return Outcome::not_started();
        }
        let Some(tool) = self.tools.get(&call.name) else {
            return Outcome::failure(ToolError::with_info(
                "ToolNotFoundError",
                "UNKNOWN_TOOL",
                format!("unknown tool \"{}\"", call.name),
            ));
        };
        let problems = violations(&tool.schema().parameters, &call.arguments, "");
        let empty = Object::new();
        let arguments = call.arguments.as_object().unwrap_or(&empty);
        if !problems.is_empty() {
            return Outcome::failure(ToolError::invalid_arguments(&problems));
        }
        let deadline = Deadline::new(cancel);
        let request = ToolCall {
            id: &call.id,
            session: &self.context,
            cancel: &deadline.token,
        };
        let (result, late) = match tool.timeout() {
            None => (guarded(tool.as_ref(), arguments, &request), None),
            Some(limit) => thread::scope(|scope| {
                let timer = scope.spawn(|| {
                    let late = !deadline.ended.wait_timeout(limit) && !cancel.is_cancelled();
                    if late {
                        deadline.token.cancel();
                    }
                    late
                });
                let result = guarded(tool.as_ref(), arguments, &request);
                deadline.ended.set();
                let late = timer.join().unwrap_or(false);
                (result, late.then_some(limit))
            }),
        };
        if let Some(limit) = late {
            return Outcome::failure(ToolError::with_info(
                "ToolTimeoutError",
                "TOOL_TIMEOUT",
                format!("tool call timed out after {}ms", limit.as_millis()),
            ));
        }
        match result {
            Ok(output) if deadline.token.is_cancelled() => Outcome::aborted(output.contexts),
            Ok(output) => Outcome {
                output,
                failed: None,
                is_final: false,
            },
            Err(error) => Outcome::failure(error),
        }
    }
}

/// One extra key of a log entry, which an older reader ignores.
fn add_details(rest: &mut Object, details: &ToolDetails) -> Result<(), SessionError> {
    let value = ubume_json::to_value(details).map_err(SessionError::Failed)?;
    rest.insert("details".into(), value);
    Ok(())
}

/// The calls of a group that are under way.
struct Group<'c> {
    calls: &'c [Call],
    /// The entry of each call that was started.
    seqs: Vec<u64>,
    outcomes: Vec<Option<Outcome>>,
    /// How many results are in the log.
    committed: usize,
    concluded: bool,
}

impl Turn<'_> {
    /// Runs the calls of one answer. True: one of them ends the turn.
    pub fn run_calls(&mut self, calls: &[Call]) -> Result<bool, SessionError> {
        let mut next = 0;
        let mut concluded = false;
        while let Some(first) = calls.get(next) {
            let parallel = self.agent.runs_in_parallel(first);
            let end = if parallel { calls.len() } else { next + 1 };
            let group = self.run_group(&calls[next..end])?;
            next += group.seqs.len();
            concluded |= group.concluded;
            if self.cancel.is_cancelled() {
                for call in &calls[next..] {
                    let seq = self.log_call(call)?;
                    self.log_result(call, Outcome::not_started(), seq)?;
                }
                break;
            }
        }
        Ok(concluded)
    }

    /// Runs the first of `calls` and every following one that may run next to it.
    fn run_group<'c>(&mut self, calls: &'c [Call]) -> Result<Group<'c>, SessionError> {
        let agent = self.agent;
        let cancel = self.cancel.clone();
        let mut group = Group {
            calls,
            seqs: Vec::new(),
            outcomes: calls.iter().map(|_| None).collect(),
            committed: 0,
            concluded: false,
        };
        let (done, results) = mpsc::channel();
        thread::scope(|scope| {
            let mut running = 0;
            loop {
                while running < MAX_PARALLEL && !cancel.is_cancelled() {
                    let index = group.seqs.len();
                    let Some(call) = calls.get(index) else { break };
                    if index > 0 && !agent.runs_in_parallel(call) {
                        break;
                    }
                    group.seqs.push(self.log_call(call)?);
                    if let Some(outcome) = agent.admit(call, &cancel) {
                        group.outcomes[index] = Some(outcome);
                    } else {
                        let (done, cancel) = (done.clone(), &cancel);
                        let work = move || {
                            // The group waits for every call it has started.
                            let run = AssertUnwindSafe(|| agent.dispatch(call, cancel));
                            let failed = |_| Outcome::final_failure("the tool failed unexpectedly");
                            let outcome = catch_unwind(run).unwrap_or_else(failed);
                            let _ = done.send((index, outcome));
                        };
                        let thread = thread::Builder::new().name("tool".into());
                        match thread.spawn_scoped(scope, work) {
                            Ok(_) => running += 1,
                            Err(error) => {
                                let outcome = Outcome::final_failure(error.to_string());
                                group.outcomes[index] = Some(outcome);
                            }
                        }
                    }
                    self.commit(&mut group)?;
                }
                if running == 0 {
                    return Ok(());
                }
                if let Ok((index, outcome)) = results.recv() {
                    group.outcomes[index] = Some(outcome);
                    running -= 1;
                }
                self.commit(&mut group)?;
            }
        })?;
        Ok(group)
    }

    /// Logs the results that are there, up to the first call that has none yet.
    fn commit(&mut self, group: &mut Group<'_>) -> Result<(), SessionError> {
        while let Some(outcome) = group
            .outcomes
            .get_mut(group.committed)
            .and_then(Option::take)
        {
            let call = &group.calls[group.committed];
            let mut outcome = self.finish(call, outcome);
            let contexts = std::mem::take(&mut outcome.output.contexts);
            group.concluded |= outcome.failed.is_none() && outcome.output.concludes_turn;
            self.log_result(call, outcome, group.seqs[group.committed])?;
            for context in contexts {
                self.agent.enqueue(Target::NextStep, context)?;
            }
            group.committed += 1;
        }
        Ok(())
    }

    /// What is done to every result before the model gets it.
    fn finish(&mut self, call: &Call, mut outcome: Outcome) -> Outcome {
        if !outcome.is_final {
            // Before a long result is shortened for the model.
            bound_details(&mut outcome.output);
            let context = &self.agent.context;
            let reminder = self.work.reminder.observe(&call.name, &call.arguments);
            let content = std::mem::take(&mut outcome.output.content);
            let store = context.spill.as_ref();
            outcome.output.content = spill::fit(content, &call.name, &context.id, store);
            outcome.output.contexts.extend(reminder);
            if outcome.failed.is_none() && self.cancel.is_cancelled() {
                outcome = Outcome::aborted(outcome.output.contexts);
            }
        }
        if outcome.failed.is_none()
            && FILE_TOOLS.contains(&call.name.as_str())
            && let Some(path) = call.arguments["file_path"].as_str().map(js::trim)
            && !path.is_empty()
        {
            self.work.touched.push(path.to_string());
        }
        outcome
    }

    fn log_call(&self, call: &Call) -> Result<u64, SessionError> {
        let mut rest = Object::new();
        rest.insert("callId".into(), call.id.as_str().into());
        rest.insert("name".into(), call.name.as_str().into());
        rest.insert("arguments".into(), call.raw.as_str().into());
        if self.agent.tools.logs_details() {
            let details = call_details(&call.name, &call.arguments);
            add_details(&mut rest, &details)?;
        }
        Ok(self.log("tool/call", rest)?.seq)
    }

    fn log_result(&self, call: &Call, outcome: Outcome, seq: u64) -> Result<(), SessionError> {
        let Outcome { output, failed, .. } = outcome;
        let message = Message::tool_result(&call.id, output.content, failed.is_some());
        let mut rest = Object::new();
        rest.insert("message".into(), message.to_value());
        if let Some(Some((name, code))) = failed {
            let error = ubume_json::json!({ "name": name, "code": code });
            rest.insert("error".into(), error);
        }
        if let Some(meta) = output.meta {
            rest.insert("meta".into(), meta);
        }
        if self.agent.tools.logs_details() && !output.details.is_empty() {
            add_details(&mut rest, &output.details)?;
        }
        let data = step_data(self.turn, self.step, rest);
        let entry = NewEvent::append("tool/result", data).from_events(vec![seq]);
        self.agent.session.append(entry)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use ubume_json::json;

    use super::*;

    #[test]
    fn a_row_names_what_a_call_acts_on_without_the_secrets_of_a_link() {
        let opened = json!({ "url": "http://me:secret@localhost:3000/a?token=secret#secret" });
        let details = call_details("browser_open", &opened);
        assert_eq!(details.target.as_deref(), Some("http://localhost:3000/a"));
        let typed = call_details("browser_type", &json!({ "text": "secret" }));
        assert_eq!(typed, ToolDetails::new(ToolKind::Tool, None));
        let viewed = call_details(
            "str_replace_editor",
            &json!({ "command": "view", "path": "/a" }),
        );
        assert_eq!(
            viewed,
            ToolDetails::new(ToolKind::Read, Some("/a".to_string()))
        );
        // Arguments that are not what they should be name nothing.
        let odd = call_details("read", &json!({ "file_path": ["a"] }));
        assert_eq!(odd, ToolDetails::new(ToolKind::Read, None));
        assert_eq!(call_details("edit", &json!("nonsense")).target, None);
    }

    #[test]
    fn a_browser_result_that_is_shown_as_its_summary_keeps_no_output_lines() {
        let long = "page\n".repeat(MAX_TOOL_TEXT);
        let mut output = ToolOutput::text(long.as_str());
        output.meta = Some(json!({ "browserSummary": "Opened the page." }));
        bound_details(&mut output);
        assert_eq!(output.details.output_tail, None);
        output.meta = None;
        bound_details(&mut output);
        assert!(output.details.output_tail.is_some());
    }
}
