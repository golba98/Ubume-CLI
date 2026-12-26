//! Replays `golden/term/input_filter.json` and `golden/term/input_query.json`, dumped from the
//! reference's `terminalQueryInput.ts` by `parity/term/input_query.ts`, and ports the
//! reference's `terminalQueryInput.test.ts`.

use serde::Deserialize;
use ubume_term::input::{TerminalQueryInput, TerminalReplyFilter, Utf8Decoder};
use ubume_testkit::{Report, load_golden};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Push {
    chunk: String,
    active: bool,
    input: String,
    replies: Vec<String>,
    has_pending: bool,
    is_reply_prefix: bool,
}

#[derive(Deserialize)]
struct FilterSequence {
    pushes: Vec<Push>,
    flush: String,
}

#[derive(Deserialize)]
struct FilterGolden {
    filter: Vec<FilterSequence>,
}

#[test]
fn reply_filter_matches_the_reference() {
    let golden: FilterGolden = load_golden("term", "input_filter.json");
    let mut report = Report::default();
    for (number, sequence) in golden.filter.into_iter().enumerate() {
        let mut filter = TerminalReplyFilter::new();
        for (index, push) in sequence.pushes.into_iter().enumerate() {
            let what = |field: &str| format!("filter {number} push {index} {field}");
            let result = filter.push(&push.chunk, push.active);
            report.check(|| what("input"), result.input, push.input);
            report.check(|| what("replies"), result.replies, push.replies);
            report.check(
                || what("hasPending"),
                filter.has_pending(),
                push.has_pending,
            );
            report.check(
                || what("isReplyPrefix"),
                filter.is_reply_prefix(),
                push.is_reply_prefix,
            );
        }
        report.check(
            || format!("filter {number} flush"),
            filter.flush(),
            sequence.flush,
        );
    }
    report.finish("input_filter");
}

#[derive(Deserialize, Debug, PartialEq)]
struct Output {
    kind: String,
    value: String,
    query: Option<u64>,
}

#[derive(Deserialize)]
struct Step {
    action: String,
    now: f64,
    written: Vec<String>,
    output: Vec<Output>,
    raw: Option<bool>,
    bytes: Option<Vec<u8>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Session {
    initial_raw: bool,
    steps: Vec<Step>,
}

#[derive(Deserialize)]
struct DecoderCase {
    chunks: Vec<Vec<u8>>,
    texts: Vec<String>,
}

#[derive(Deserialize)]
struct QueryGolden {
    query: String,
    sessions: Vec<Session>,
    decoder: Vec<DecoderCase>,
}

fn outputs(output: ubume_term::input::terminal_query_input::QueryInputOutput) -> Vec<Output> {
    let inputs = output.input.into_iter().map(|value| Output {
        kind: "input".into(),
        value,
        query: None,
    });
    let replies = output.replies.into_iter().map(|(token, value)| Output {
        kind: "reply".into(),
        value,
        query: Some(token),
    });
    inputs.chain(replies).collect()
}

#[test]
fn query_input_sessions_match_the_reference() {
    let golden: QueryGolden = load_golden("term", "input_query.json");
    let mut report = Report::default();
    for (number, session) in golden.sessions.into_iter().enumerate() {
        let mut broker = TerminalQueryInput::new();
        let mut raw = session.initial_raw;
        let mut token = 0;
        for (index, step) in session.steps.into_iter().enumerate() {
            let what = |field: &str| format!("session {number} step {index} {field}");
            let mut written = Vec::new();
            let mut output = Vec::new();
            match step.action.as_str() {
                "query" => {
                    report.check(|| what("raw"), Some(raw), step.raw);
                    written.extend(broker.query(&golden.query, token, raw, step.now));
                    token += 1;
                }
                "raw-on" => {
                    raw = true;
                    written.extend(broker.set_raw_mode(true, step.now));
                }
                "raw-off" => {
                    raw = false;
                    written.extend(broker.set_raw_mode(false, step.now));
                }
                "wait" => output = outputs(broker.poll(step.now)),
                "data" => {
                    let bytes = step.bytes.clone().unwrap_or_default();
                    output = outputs(broker.input(&bytes, step.now));
                }
                other => panic!("unknown action {other}"),
            }
            report.check(|| what("written"), written, step.written);
            report.check(|| what("output"), output, step.output);
        }
    }
    report.finish("input_query");
}

#[test]
fn utf8_decoding_matches_the_reference_runtime() {
    let golden: QueryGolden = load_golden("term", "input_query.json");
    let mut report = Report::default();
    for case in golden.decoder {
        let mut decoder = Utf8Decoder::new();
        let got: Vec<String> = case
            .chunks
            .iter()
            .map(|chunk| decoder.write(chunk))
            .collect();
        report.check(|| format!("decoding {:?}", case.chunks), got, case.texts);
    }
    report.finish("input_decoder");
}

// Ported from `terminalQueryInput.test.ts`.

#[test]
fn fragmented_terminal_replies_are_consumed_while_concurrent_typing_survives() {
    let mut filter = TerminalReplyFilter::new();
    let parts = [
        "hello\u{1b}_Gi=31",
        "4159;OK\u{1b}",
        "\\🌱\u{1b}P>|kit",
        "ty(0.47.1)\u{1b}\\",
        "\u{1b}[?62;4cworld",
    ];
    let mut input = String::new();
    let mut replies = Vec::new();
    for part in parts {
        let result = filter.push(part, true);
        input.push_str(&result.input);
        replies.extend(result.replies);
    }
    assert_eq!(input, "hello🌱world");
    assert_eq!(replies.len(), 3);
    assert_eq!(filter.flush(), "");
}

#[test]
fn ordinary_key_sequences_unrelated_graphics_replies_and_non_probed_streams_pass_unchanged() {
    let text = "\u{1b}[?31u\u{1b}[A\u{3}\u{1b}[200~paste\u{1b}[201~\u{1b}_Gi=999;OK\u{1b}\\";
    let mut filter = TerminalReplyFilter::new();
    assert_eq!(filter.push(text, true).input, text);
    assert_eq!(
        filter.push("\u{1b}_Gi=314159;OK\u{1b}\\", false).input,
        "\u{1b}_Gi=314159;OK\u{1b}\\"
    );
    assert_eq!(filter.push("\u{1b}", true).input, "");
    assert_eq!(filter.flush(), "\u{1b}");
}

#[test]
fn malformed_responses_cannot_grow_the_pending_input_buffer_indefinitely() {
    let mut filter = TerminalReplyFilter::new();
    let malformed = format!("\u{1b}P>|{}", "x".repeat(1000));
    let input = filter.push(&malformed, true).input;
    assert_eq!(input + &filter.flush(), malformed);
}

#[test]
fn fragmented_image_capability_cell_size_and_background_replies_never_reach_input() {
    let mut filter = TerminalReplyFilter::new();
    let replies = [
        "\u{1b}[6;24;12t",
        "\u{1b}]11;rgb:ffff/aaaa/0000\u{7}",
        "\u{1b}]1337;Capabilities=F\u{1b}\\",
        "\u{1b}]1337;ReportCellSize=20;9;2\u{7}",
    ];
    for expected in replies {
        let mut input = String::new();
        let mut received = Vec::new();
        for character in expected.chars() {
            let part = filter.push(&character.to_string(), true);
            input.push_str(&part.input);
            received.extend(part.replies);
        }
        assert_eq!(input, "");
        assert_eq!(received, [expected]);
    }
    assert_eq!(
        filter.push("\u{1b}[6;2~typed", true).input,
        "\u{1b}[6;2~typed"
    );
}
