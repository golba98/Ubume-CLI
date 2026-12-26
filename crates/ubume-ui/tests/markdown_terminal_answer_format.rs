//! Replays the local-path formatting goldens dumped from the reference by
//! `parity/ui/markdown_terminal_answer_format.ts`.

use serde::Deserialize;
use ubume_testkit::{Report, load_golden};
use ubume_ui::render::terminal_answer_format::{
    format_local_path_for_terminal, format_terminal_answer_inline,
};

#[derive(Deserialize)]
struct Case {
    input: String,
    output: String,
}

#[derive(Deserialize)]
struct Golden {
    paths: Vec<Case>,
    inline: Vec<Case>,
}

#[test]
fn local_paths_and_answers_match_the_reference() {
    let golden: Golden = load_golden("ui", "markdown_terminal_answer_format.json");
    let mut report = Report::default();
    for case in &golden.paths {
        report.check(
            || format!("path {:?}", case.input),
            format_local_path_for_terminal(&case.input),
            case.output.clone(),
        );
    }
    for case in &golden.inline {
        report.check(
            || format!("inline {:?}", case.input),
            format_terminal_answer_inline(&case.input),
            case.output.clone(),
        );
    }
    report.finish("terminal answer format");
}
