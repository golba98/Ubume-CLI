//! Replays the approval-text goldens dumped by `parity/ui/panels_work_tool_approval_layout.ts`.

use serde::Deserialize;
use ubume_core::providers::types::ToolApprovalRequest;
use ubume_testkit::{Report, load_golden};
use ubume_ui::panels::tool_approval_layout::{
    approval_evidence_rows, visible_approval_text, wrap_approval_text,
};

#[derive(Deserialize)]
struct Wrapped {
    width: usize,
    rows: Vec<String>,
}

#[derive(Deserialize)]
struct WrapCase {
    text: String,
    visible: String,
    wraps: Vec<Wrapped>,
}

#[derive(Deserialize)]
struct EvidenceCase {
    request: ToolApprovalRequest,
    rows: Vec<Wrapped>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Golden {
    wraps: Vec<WrapCase>,
    evidence: Vec<EvidenceCase>,
    hard_wraps: Vec<WrapCase>,
    hard_evidence: Vec<EvidenceCase>,
}

#[test]
fn approval_text_matches_the_reference() {
    let golden: Golden = load_golden("ui", "panels_work_tool_approval_layout.json");
    let mut report = Report::default();
    for case in golden.wraps.iter().chain(&golden.hard_wraps) {
        report.check(
            || format!("visible {:?}", case.text),
            visible_approval_text(&case.text),
            case.visible.clone(),
        );
        for wrap in &case.wraps {
            report.check(
                || format!("wrap {:?} at {}", case.text, wrap.width),
                wrap_approval_text(&case.text, wrap.width),
                wrap.rows.clone(),
            );
        }
    }
    for case in golden.evidence.iter().chain(&golden.hard_evidence) {
        for wrap in &case.rows {
            report.check(
                || format!("evidence {:?} at {}", case.request, wrap.width),
                approval_evidence_rows(&case.request, wrap.width),
                wrap.rows.clone(),
            );
        }
    }
    report.finish("panels_work_tool_approval_layout");
}
