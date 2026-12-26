//! Replays the sanitizer goldens dumped from the reference by `parity/text/sanitize.ts`.

use serde::Deserialize;
use ubume_testkit::{Report, load_golden};
use ubume_text::sanitize::{
    SanitizeOptions, sanitize_terminal_input, sanitize_terminal_lines,
    sanitize_terminal_output_with, sanitize_terminal_stream_chunk,
};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OptionCase {
    preserve_tabs: bool,
    tab_size: usize,
    out: String,
}

#[derive(Deserialize)]
struct OutputCase {
    raw: String,
    cases: Vec<OptionCase>,
    chunk: String,
    input: String,
}

#[derive(Deserialize)]
struct LinesCase {
    lines: Vec<String>,
    out: Vec<String>,
}

#[derive(Deserialize)]
struct Golden {
    output: Vec<OutputCase>,
    lines: Vec<LinesCase>,
}

#[test]
fn the_sanitizer_matches_the_reference() {
    let golden: Golden = load_golden("text", "sanitize.json");
    let mut report = Report::default();
    for case in &golden.output {
        for option in &case.cases {
            let options = SanitizeOptions {
                preserve_tabs: option.preserve_tabs,
                tab_size: option.tab_size,
            };
            report.check(
                || format!("{:?} with {options:?}", case.raw),
                sanitize_terminal_output_with(&case.raw, options),
                option.out.clone(),
            );
        }
        report.check(
            || format!("chunk {:?}", case.raw),
            sanitize_terminal_stream_chunk(&case.raw).as_ref(),
            case.chunk.as_str(),
        );
        report.check(
            || format!("input {:?}", case.raw),
            sanitize_terminal_input(&case.raw),
            case.input.clone(),
        );
    }
    for case in &golden.lines {
        report.check(
            || format!("lines {:?}", case.lines),
            &sanitize_terminal_lines(&case.lines),
            &case.out,
        );
    }
    report.finish("sanitizer");
}

#[test]
fn strips_bidi_override_controls_and_runs_linear_time_dcs_stripping_on_incomplete_inputs() {
    use ubume_text::sanitize::sanitize_terminal_output;
    let bidi = "safe\u{202E}evil\u{2066}test\u{200F}";
    assert_eq!(sanitize_terminal_output(bidi), "safeeviltest");
    assert_eq!(sanitize_terminal_stream_chunk(bidi), "safeeviltest");
    for mark in [
        "\u{61C}", "\u{200E}", "\u{202A}", "\u{202D}", "\u{2067}", "\u{2069}",
    ] {
        assert_eq!(sanitize_terminal_output(&format!("a{mark}b")), "ab");
    }
    // Neighbours of the ranges are ordinary characters and stay.
    for kept in [
        "\u{200D}", "\u{202F}", "\u{2065}", "\u{206A}", "\u{200B}", "\u{061B}",
    ] {
        let text = format!("a{kept}b");
        assert_eq!(sanitize_terminal_output(&text), text);
    }

    // Unterminated openers must cost one pass, not one pass per opener or per ESC.
    let start = std::time::Instant::now();
    let crafted = format!("{}tail", "\u{1b}P".repeat(200_000));
    let result = sanitize_terminal_output(&crafted);
    let long = format!("\u{1b}P{}", "x".repeat(2_000_000));
    let long_result = sanitize_terminal_output(&long);
    assert!(
        start.elapsed() < std::time::Duration::from_secs(5),
        "DCS stripping must not backtrack"
    );
    assert!(!result.contains('\u{1b}'));
    assert!(!long_result.contains('\u{1b}'));
}

#[test]
fn a_device_control_string_body_ends_at_the_first_escape() {
    use ubume_text::sanitize::sanitize_terminal_output;
    // An ESC inside the body ends the match attempt, so the opener is not a string any more;
    // the later passes remove the lone ESCs and the `ESC \` pair and keep the text.
    assert_eq!(sanitize_terminal_output("\u{1b}Pabc\u{1b}\\d"), "d");
    assert_eq!(sanitize_terminal_output("\u{1b}Pa\u{1b}b\u{1b}\\c"), "abc");
}
