//! Which submissions bypass the slash-command parser: `golden/cli/app_input_submit_steps.json`
//! replayed against [`match_direct_command`]. The golden also records what the reference does
//! for each; the tests that run those actions wait for the packages that own what they call.

use serde::Deserialize;
use ubume_cli::app::input::submit_steps::{DirectCommand, match_direct_command};
use ubume_json::Value;
use ubume_testkit::{Report, load_golden};
use ubume_ui::panels::workbench_panel::WorkbenchView;

#[derive(Deserialize)]
struct Case {
    value: String,
    provider: Option<String>,
    matched: bool,
    calls: Vec<Value>,
}

#[derive(Deserialize)]
struct Golden {
    cases: Vec<Case>,
}

/// The first call that says what a matched submission is for.
fn expected(case: &Case) -> Option<DirectCommand> {
    if !case.matched {
        return None;
    }
    let name = |call: &Value| call[0].as_str().unwrap_or_default().to_string();
    for call in &case.calls {
        match name(call).as_str() {
            "openWorkbench" => {
                let view = match call[1].as_str().unwrap_or_default() {
                    "queue" => WorkbenchView::Queue,
                    "transcript" => WorkbenchView::Transcript,
                    "diff" => WorkbenchView::Diff,
                    _ => WorkbenchView::Rewind,
                };
                return Some(DirectCommand::Workbench(view));
            }
            "handleSendNow" => return Some(DirectCommand::SendNow),
            "resumeConversation" => {
                return Some(DirectCommand::Resume(
                    call[1].as_str().unwrap_or_default().to_string(),
                ));
            }
            _ => {}
        }
    }
    // The rest are `/codexa` (which always says or does something for the composer) and
    // `/perf` (which posts its report first).
    let perf = case.calls.iter().any(|call| call[2] == "Perf report");
    Some(if perf {
        DirectCommand::Perf
    } else {
        DirectCommand::Codexa
    })
}

#[test]
fn the_same_submissions_bypass_the_parser_as_in_the_reference() {
    let golden: Golden = load_golden("cli", "app_input_submit_steps.json");
    let mut report = Report::default();
    for (number, case) in golden.cases.iter().enumerate() {
        report.check(
            || {
                format!(
                    "{:?} on {:?} (case {number})",
                    case.value,
                    case.provider.as_deref().unwrap_or("-")
                )
            },
            match_direct_command(&case.value),
            expected(case),
        );
    }
    report.finish("app_input_submit_steps");
}
