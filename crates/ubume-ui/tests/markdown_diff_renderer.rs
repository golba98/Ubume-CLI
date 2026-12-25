//! Replays the diff classification goldens dumped from the reference by
//! `parity/ui/markdown_diff_renderer.ts`.

use serde::Deserialize;
use ubume_testkit::{Report, load_golden};
use ubume_ui::render::diff_renderer::{
    DiffRenderLine, DiffRenderLineType, DiffRenderOptions, is_unified_diff, maybe_render_diff,
    render_unified_diff,
};

#[derive(Deserialize, Debug, PartialEq)]
struct Line {
    #[serde(rename = "type")]
    kind: DiffRenderLineType,
    text: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Case {
    text: String,
    plain: bool,
    forced: bool,
    lines: Vec<Line>,
    forced_lines: Vec<Line>,
    maybe: Option<Vec<Line>>,
}

#[derive(Deserialize)]
struct Golden {
    cases: Vec<Case>,
}

fn lines(rendered: Vec<DiffRenderLine>) -> Vec<Line> {
    rendered
        .into_iter()
        .map(|line| Line {
            kind: line.kind,
            text: line.text,
        })
        .collect()
}

#[test]
fn diff_detection_and_classification_match_the_reference() {
    let golden: Golden = load_golden("ui", "markdown_diff_renderer.json");
    let plain = DiffRenderOptions::default();
    let forced = DiffRenderOptions { force: true };
    let mut report = Report::default();
    for case in &golden.cases {
        let what = || format!("{:?}", case.text);
        report.check(what, is_unified_diff(&case.text, plain), case.plain);
        report.check(what, is_unified_diff(&case.text, forced), case.forced);
        report.check(
            what,
            lines(render_unified_diff(&case.text, plain)),
            case.lines.iter().map(clone_line).collect(),
        );
        report.check(
            what,
            lines(render_unified_diff(&case.text, forced)),
            case.forced_lines.iter().map(clone_line).collect(),
        );
        report.check(
            what,
            maybe_render_diff(&case.text, plain).map(lines),
            case.maybe
                .as_ref()
                .map(|maybe| maybe.iter().map(clone_line).collect()),
        );
    }
    report.finish("diff renderer");
}

fn clone_line(line: &Line) -> Line {
    Line {
        kind: line.kind,
        text: line.text.clone(),
    }
}
