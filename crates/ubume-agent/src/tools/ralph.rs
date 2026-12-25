//! `ralph`: fresh children, one after another, on one objective. Reference: `dsh-tool-ralph`.

use std::sync::Arc;

use ubume_json::{Object, Value, json, stringify, stringify_pretty};
use ubume_text::js;

use crate::context::prompt::order;
use crate::message::ToolSchema;
use crate::runtime::{Kit, Shared};
use crate::tool::{Tool, ToolCall, ToolError, ToolOutput};
use crate::tools::workflow::engine::{self, EngineProgram, Limits, Script, Stop};
use crate::tools::workflow::{Children, Runner};

/// What the system prompt says about it.
const PROMPT: &str = "Use the ralph tool ONLY when the direct human explicitly asks for a Ralph loop or \
    fresh-agent iterative execution. Each Ralph round starts a fresh child with no \
    conversation seed and uses the shared workspace as durable memory. Completion and \
    blockers are worker reports, not independent evaluation. Use same-session goal tools for \
    ordinary long-running objectives, and plain subagents or workflows for bounded \
    delegation and fan-out.";

const DESCRIPTION: &str = r##"Run a foreground fresh-agent Ralph loop toward one immutable objective. Use only when the direct human explicitly asks for Ralph or fresh-agent iteration. Each round opens a new child with no parent conversation or prior child session; the shared workspace is long-term memory, and only a bounded structured report crosses rounds. The call returns when a worker reports completion or a concrete blocker, or at the round limit. Ordinary long-running same-session work belongs to goal tools."##;

/// The script every run has: the model supplies data only.
pub const SCRIPT: &str = r##"
const reportSchema = {
  type: 'object',
  properties: {
    status: { type: 'string', enum: ['continue', 'complete', 'blocked'] },
    summary: { type: 'string' },
    evidence: { type: 'array', items: { type: 'string' } },
    nextSteps: { type: 'array', items: { type: 'string' } },
    blocker: { type: 'string' },
  },
  required: ['status', 'summary', 'evidence', 'nextSteps', 'blocker'],
  additionalProperties: false,
}

function normalizedText(value) {
  return typeof value === 'string' && value.length > 0 && value === value.trim()
}

function normalizedList(value) {
  return Array.isArray(value) && value.every(normalizedText)
}

function validateReport(report) {
  if (report === null || typeof report !== 'object' || Array.isArray(report)) {
    throw new Error('Ralph child returned no structured round report')
  }
  if (!normalizedText(report.summary)) {
    throw new Error('Ralph round report summary must be non-empty and normalized')
  }
  if (!normalizedList(report.evidence) || !normalizedList(report.nextSteps)) {
    throw new Error('Ralph round report evidence and nextSteps must contain only non-empty normalized strings')
  }
  if (typeof report.blocker !== 'string' || report.blocker !== report.blocker.trim()) {
    throw new Error('Ralph round report blocker must be a normalized string')
  }
  switch (report.status) {
    case 'continue':
      if (report.nextSteps.length === 0 || report.blocker !== '') {
        throw new Error('a continuing Ralph report needs nextSteps and an empty blocker')
      }
      break
    case 'complete':
      if (report.evidence.length === 0 || report.nextSteps.length !== 0 || report.blocker !== '') {
        throw new Error('a complete Ralph report needs evidence, no nextSteps, and an empty blocker')
      }
      break
    case 'blocked':
      if (!normalizedText(report.blocker)) {
        throw new Error('a blocked Ralph report needs a concrete blocker')
      }
      break
    default:
      throw new Error('Ralph round report status is invalid')
  }
  const serialized = JSON.stringify(report)
  if (serialized.length > args.maxHandoffChars) {
    throw new Error('Ralph round report exceeds maxHandoffChars (' + serialized.length + ' > ' + args.maxHandoffChars + ')')
  }
  return report
}

let previous
phase('Fresh-agent rounds')
for (let round = 1; round <= args.maxRounds; round += 1) {
  const prior = previous === undefined ? '(none — this is the first round)' : JSON.stringify(previous)
  const prompt = [
    'You are one fresh worker in a foreground Ralph loop. You receive no parent conversation and no prior child session. Do not call the ralph tool: this round already is its worker.',
    'Immutable objective:\n' + args.objective,
    'Ralph round: ' + round + ' of ' + args.maxRounds + '.',
    'The shared workspace and its current working tree are the long-term memory and source of truth. Inspect them before acting, preserve existing work, perform concrete in-scope work, and verify what you change. Treat the previous report only as a bounded handoff; confirm it against the workspace.',
    'Previous structured handoff:\n' + prior,
    'Return one report with exact normalized strings. Use status continue with at least one nextSteps entry while useful work remains; complete only with concrete evidence and no nextSteps; blocked only when no meaningful progress is possible without human input or an external-state change. blocker must be empty unless blocked.',
  ].join('\n\n')
  const rawReport = await agent(prompt, {
    label: 'Ralph round ' + round,
    phase: 'Fresh-agent rounds',
    schema: reportSchema,
  })
  if (rawReport === null) {
    return { status: 'round-failed', roundsStarted: round, lastReport: previous ?? null }
  }
  const report = validateReport(rawReport)
  if (report.status === 'complete') return { status: 'complete', roundsStarted: round, report }
  if (report.status === 'blocked') return { status: 'blocked', roundsStarted: round, report }
  previous = report
}
return { status: 'budget-limited', roundsStarted: args.maxRounds, report: previous }
"##;

/// The name the script's frames carry.
pub const SCRIPT_NAME: &str = "ralph-loop";

const MAX_ROUNDS: u64 = 64;
const MAX_HANDOFF_CHARS: usize = 16_384;
const MAX_RESULT_CHARS: usize = 16_384;
const TRUNCATION_NOTICE: &str = "\n… [truncated]";

pub fn kit(shared: &Shared) -> Kit {
    let schema = json!({
        "type": "object",
        "properties": {
            "objective": {
                "type": "string",
                "description": "The immutable completion objective for every fresh Ralph round."
            },
            "maxRounds": {
                "type": "number",
                "description": "Optional positive safe-integer round cap, bounded by the deployment ceiling."
            }
        },
        "required": [
            "objective"
        ]
    });
    let tool = Arc::new(Ralph {
        schema: ToolSchema {
            name: "ralph".to_string(),
            description: DESCRIPTION.to_string(),
            parameters: schema.as_object().cloned().unwrap_or_default(),
        },
        children: Children::new(shared),
        program: EngineProgram::new(&shared.host, &shared.program),
    });
    Kit::new(vec![tool], "tool:ralph", order::RALPH, PROMPT)
}

/// The round cap of a call that asked for `requested`.
pub fn max_rounds(requested: Option<f64>) -> Result<u64, String> {
    let Some(value) = requested else {
        return Ok(MAX_ROUNDS);
    };
    // The largest integer a JavaScript number holds exactly.
    if value.fract() != 0.0 || !(1.0..=9_007_199_254_740_991.0).contains(&value) {
        return Err("Ralph maxRounds must be a positive safe integer".to_string());
    }
    if value > MAX_ROUNDS as f64 {
        let value = js::number_to_string(value);
        return Err(format!(
            "Ralph maxRounds {value} exceeds the deployment ceiling {MAX_ROUNDS}"
        ));
    }
    Ok(value as u64)
}

fn normalized_text(value: &Value) -> bool {
    value
        .as_str()
        .is_some_and(|text| !text.is_empty() && text == js::trim(text))
}

fn normalized_list(value: &Value) -> bool {
    value
        .as_array()
        .is_some_and(|entries| entries.iter().all(normalized_text))
}

fn has_keys(record: &Object, keys: &[&str]) -> bool {
    record.len() == keys.len() && keys.iter().all(|key| record.contains_key(*key))
}

/// Checks a report that has crossed from the script, and puts its fields in order.
fn read_report(value: &Value, status: &str, max_chars: usize) -> Result<Value, String> {
    let malformed = || "Ralph workflow returned a malformed round report".to_string();
    let record = value.as_object().ok_or_else(malformed)?;
    let keys = ["blocker", "evidence", "nextSteps", "status", "summary"];
    let blocker = value["blocker"].as_str();
    if !has_keys(record, &keys)
        || value["status"] != status
        || !normalized_text(&value["summary"])
        || !normalized_list(&value["evidence"])
        || !normalized_list(&value["nextSteps"])
        || blocker.is_none_or(|blocker| blocker != js::trim(blocker))
    {
        return Err(malformed());
    }
    let empty = |key: &str| value[key].as_array().is_some_and(Vec::is_empty);
    let unblocked = blocker == Some("");
    let invalid = |what: &str| Err(format!("Ralph workflow returned an invalid {what} report"));
    match status {
        "continue" if empty("nextSteps") || !unblocked => return invalid("continuing"),
        "complete" if empty("evidence") || !empty("nextSteps") || !unblocked => {
            return invalid("completion");
        }
        "blocked" if !normalized_text(&value["blocker"]) => return invalid("blocked"),
        _ => {}
    }
    let report = json!({
        "status": status,
        "summary": value["summary"],
        "evidence": value["evidence"],
        "nextSteps": value["nextSteps"],
        "blocker": value["blocker"],
    });
    let chars = js::utf16_len(&stringify(&report));
    if chars > max_chars {
        return Err(format!(
            "Ralph workflow returned an oversized handoff ({chars} > {max_chars})"
        ));
    }
    Ok(report)
}

/// How the loop ended.
#[derive(Debug, PartialEq)]
pub struct RunResult {
    pub status: &'static str,
    pub rounds: u64,
    /// The report it ended on; for a round that failed, the last one before it.
    pub report: Option<Value>,
}

/// Checks what the script returned.
pub fn read_run_result(
    value: &Value,
    max_rounds: u64,
    max_handoff_chars: usize,
) -> Result<RunResult, String> {
    let malformed = || "Ralph workflow returned a malformed terminal result".to_string();
    let record = value.as_object().ok_or_else(malformed)?;
    let rounds = value["roundsStarted"]
        .as_f64()
        .filter(|rounds| rounds.fract() == 0.0 && *rounds >= 1.0 && *rounds <= max_rounds as f64)
        .ok_or_else(malformed)? as u64;
    let report = |key: &str, status: &str| read_report(&value[key], status, max_handoff_chars);
    let shaped = |keys: &[&str]| has_keys(record, keys).then_some(()).ok_or_else(malformed);
    let ending = ["report", "roundsStarted", "status"];
    let (status, report) = match value["status"].as_str() {
        Some("complete") => {
            shaped(&ending)?;
            ("complete", Some(report("report", "complete")?))
        }
        Some("blocked") => {
            shaped(&ending)?;
            ("blocked", Some(report("report", "blocked")?))
        }
        Some("budget-limited") => {
            shaped(&ending)?;
            if rounds != max_rounds {
                return Err(
                    "Ralph workflow returned budget-limited before the round limit".to_string(),
                );
            }
            ("budget-limited", Some(report("report", "continue")?))
        }
        Some("round-failed") => {
            shaped(&["lastReport", "roundsStarted", "status"])?;
            let none = value["lastReport"].is_null();
            if rounds == 1 {
                if !none {
                    return Err(
                        "Ralph workflow returned an invalid first-round failure".to_string()
                    );
                }
                ("round-failed", None)
            } else if none {
                return Err(
                    "Ralph workflow returned a round failure without its last handoff".to_string(),
                );
            } else {
                ("round-failed", Some(report("lastReport", "continue")?))
            }
        }
        _ => return Err("Ralph workflow returned an unknown terminal status".to_string()),
    };
    Ok(RunResult {
        status,
        rounds,
        report,
    })
}

/// Keeps a result within `max_chars` UTF-16 units, the notice of the cut included.
fn bound(text: String, max_chars: usize) -> String {
    if js::utf16_len(&text) <= max_chars {
        return text;
    }
    let notice = js::utf16_len(TRUNCATION_NOTICE);
    if max_chars <= notice {
        return js::slice(TRUNCATION_NOTICE, 0, max_chars as i64).to_string();
    }
    let kept = js::slice(&text, 0, (max_chars - notice) as i64);
    format!("{kept}{TRUNCATION_NOTICE}")
}

/// What the model reads of a loop that ended.
pub fn render(result: &RunResult, max_chars: usize) -> String {
    let count = result.rounds;
    let plural = if count == 1 { "" } else { "s" };
    let rounds = format!("{count} round{plural}");
    let pretty = result.report.as_ref().map(stringify_pretty);
    let head = match result.status {
        "complete" => format!("Ralph worker reported completion after {rounds}."),
        "blocked" => format!("Ralph worker reported a blocker after {rounds}."),
        "budget-limited" => {
            format!("Ralph reached its {rounds} limit; the worker reported work remaining.")
        }
        _ => {
            let head =
                format!("Ralph round {count} child failed before producing a structured report.");
            let rest = pretty.map_or_else(
                || "No previous handoff was available.".to_string(),
                |last| format!("Last successful handoff:\n{last}"),
            );
            return bound(format!("{head}\n{rest}"), max_chars);
        }
    };
    let report = pretty.unwrap_or_default();
    bound(format!("{head}\nFinal report:\n{report}"), max_chars)
}

struct Ralph {
    schema: ToolSchema,
    children: Children,
    program: EngineProgram,
}

impl Tool for Ralph {
    fn schema(&self) -> &ToolSchema {
        &self.schema
    }

    fn execute(&self, arguments: &Object, call: &ToolCall<'_>) -> Result<ToolOutput, ToolError> {
        let Some((runtime, parent)) = self.children.of(call) else {
            return Err(ToolError::new(
                "Ralph tool requires a calling agent (exec.agent was undefined)",
            ));
        };
        let objective = arguments.get("objective").and_then(Value::as_str);
        let objective = js::trim(objective.unwrap_or_default());
        if objective.is_empty() {
            return Err(ToolError::new("Ralph objective must be a non-empty string"));
        }
        let max_rounds = max_rounds(arguments.get("maxRounds").and_then(Value::as_f64))?;
        let args = json!({
            "objective": objective,
            "maxRounds": max_rounds,
            "maxHandoffChars": MAX_HANDOFF_CHARS,
        });
        let script = Script {
            name: SCRIPT_NAME,
            body: SCRIPT,
            args: Some(&args),
        };
        let limits = Limits {
            total: max_rounds,
            ..Limits::default()
        };
        let mut runner = Runner {
            runtime,
            parent,
            record: None,
        };
        let report = engine::run(&self.program, &script, &limits, call.cancel, &mut runner);
        match report.stop {
            Stop::Completed => {}
            Stop::Cancelled => {
                let why = report.error.map(|error| format!(" ({error})"));
                let why = why.unwrap_or_default();
                return Err(ToolError::new(format!("Ralph workflow was cancelled{why}")));
            }
            Stop::Error => {
                let why = report.error.unwrap_or_else(|| "unknown error".to_string());
                return Err(ToolError::new(format!("Ralph workflow failed: {why}")));
            }
        }
        let result = read_run_result(&report.value, max_rounds, MAX_HANDOFF_CHARS)?;
        let text = render(&result, MAX_RESULT_CHARS);
        if result.status == "round-failed" {
            return Err(ToolError::new(text));
        }
        Ok(ToolOutput::text(text))
    }
}
