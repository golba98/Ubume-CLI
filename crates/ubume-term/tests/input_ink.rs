//! Replays `golden/term/input_keypress.json` and `golden/term/input_parser.json`, dumped from
//! Ink by `parity/term/input_keypress.ts` and `parity/term/input_parser.ts`.

use std::collections::HashMap;

use serde::Deserialize;
use ubume_term::input::{
    InputEvent, InputParser, Key, Keypress, Utf8Decoder, keypress::lower_case, parse_input,
    parse_keypress,
};
use ubume_testkit::{Report, load_golden};

/// Ink's keypress object as JSON writes it: fields that are `undefined` are absent.
#[derive(Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct WireKeypress {
    name: String,
    ctrl: bool,
    meta: bool,
    shift: bool,
    sequence: String,
    raw: Option<String>,
    code: Option<String>,
    #[serde(rename = "super")]
    super_key: Option<bool>,
    hyper: Option<bool>,
    caps_lock: Option<bool>,
    num_lock: Option<bool>,
    event_type: Option<String>,
    is_kitty_protocol: Option<bool>,
    is_printable: Option<bool>,
    text: Option<String>,
}

fn wire(keypress: Keypress) -> WireKeypress {
    WireKeypress {
        name: keypress.name,
        ctrl: keypress.ctrl,
        meta: keypress.meta,
        shift: keypress.shift,
        sequence: keypress.sequence,
        raw: keypress.raw,
        code: keypress.code,
        super_key: keypress.super_key,
        hyper: keypress.hyper,
        caps_lock: keypress.caps_lock,
        num_lock: keypress.num_lock,
        event_type: keypress.event_type.map(|event| event.as_str().to_string()),
        is_kitty_protocol: keypress.is_kitty_protocol.then_some(true),
        is_printable: keypress.is_kitty_protocol.then_some(keypress.is_printable),
        text: keypress.text,
    }
}

/// A handler call as the scripts write it: input, the names of the true flags, event type.
type Handler = (String, String, Option<String>);

fn flags(key: &Key) -> String {
    let named = [
        ("upArrow", key.up_arrow),
        ("downArrow", key.down_arrow),
        ("leftArrow", key.left_arrow),
        ("rightArrow", key.right_arrow),
        ("pageDown", key.page_down),
        ("pageUp", key.page_up),
        ("home", key.home),
        ("end", key.end),
        ("return", key.return_key),
        ("escape", key.escape),
        ("ctrl", key.ctrl),
        ("shift", key.shift),
        ("tab", key.tab),
        ("backspace", key.backspace),
        ("delete", key.delete),
        ("meta", key.meta),
        ("super", key.super_key),
        ("hyper", key.hyper),
        ("capsLock", key.caps_lock),
        ("numLock", key.num_lock),
    ];
    named
        .iter()
        .filter(|(_, on)| *on)
        .map(|(name, _)| *name)
        .collect::<Vec<_>>()
        .join(" ")
}

fn handler(data: &str) -> Handler {
    let call = parse_input(data);
    (
        call.input,
        flags(&call.key),
        call.key.event_type.map(|event| event.as_str().to_string()),
    )
}

#[derive(Deserialize)]
struct KeypressCase {
    input: String,
    keypress: WireKeypress,
    handler: Handler,
}

#[derive(Deserialize)]
struct KeypressGolden {
    cases: Vec<KeypressCase>,
    lower: Vec<(u32, String)>,
}

#[test]
fn keypresses_and_handler_calls_match_ink() {
    let golden: KeypressGolden = load_golden("term", "input_keypress.json");
    let mut report = Report::default();
    for case in golden.cases {
        let input = case.input;
        report.check(
            || format!("parseKeypress({input:?})"),
            wire(parse_keypress(&input)),
            case.keypress,
        );
        report.check(
            || format!("useInput for {input:?}"),
            handler(&input),
            case.handler,
        );
    }
    report.finish("input_keypress");
}

/// Kitty key names lower-case the key's character; the reference's runtime does that with
/// JavaScript's `toLowerCase`.
#[test]
fn single_character_lower_case_matches_the_reference_runtime() {
    let golden: KeypressGolden = load_golden("term", "input_keypress.json");
    let table: HashMap<u32, String> = golden.lower.into_iter().collect();
    let mut report = Report::default();
    for character in (0..=0x10ffff).filter_map(char::from_u32) {
        let want = table
            .get(&(character as u32))
            .cloned()
            .unwrap_or_else(|| character.to_string());
        report.check(
            || format!("lower case of U+{:04X}", character as u32),
            lower_case(character),
            want,
        );
    }
    report.finish("input_lower_case");
}

#[derive(Deserialize)]
struct Step {
    at: f64,
    bytes: Vec<u8>,
}

#[derive(Deserialize, Debug, PartialEq)]
#[serde(untagged)]
enum WireEvent {
    Key(String),
    Paste { paste: String },
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StepResult {
    flushed: Option<String>,
    text: Option<String>,
    events: Option<Vec<WireEvent>>,
    pending_escape: Option<bool>,
    deadline: Option<f64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Sequence {
    steps: Vec<Step>,
    results: Vec<StepResult>,
    final_flush: Option<String>,
    leftover: Option<String>,
    handler: Vec<Handler>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ParserGolden {
    flush_delay: f64,
    sequences: Vec<Sequence>,
}

fn wire_event(event: InputEvent) -> WireEvent {
    match event {
        InputEvent::Key(text) => WireEvent::Key(text),
        InputEvent::Paste(paste) => WireEvent::Paste { paste },
    }
}

#[test]
fn chunk_sequences_match_ink() {
    let golden: ParserGolden = load_golden("term", "input_parser.json");
    let mut report = Report::default();
    report.check(
        || "flush delay".into(),
        ubume_term::input::parser::PENDING_ESCAPE_FLUSH_MS,
        golden.flush_delay,
    );
    for (number, sequence) in golden.sequences.into_iter().enumerate() {
        let mut parser = InputParser::new();
        let mut decoder = Utf8Decoder::new();
        let mut emitted: Vec<String> = Vec::new();
        for (index, (step, want)) in sequence.steps.iter().zip(&sequence.results).enumerate() {
            let what = |field: &str| format!("sequence {number} step {index} {field}");
            let flushed = parser
                .flush_due(step.at)
                .map(|event| event.text().to_string());
            report.check(|| what("flushed"), flushed.clone(), want.flushed.clone());
            emitted.extend(flushed);

            let text = decoder.write(&step.bytes);
            let events = parser.push(&step.bytes, step.at);
            let read = (!text.is_empty()).then_some(text);
            report.check(|| what("text"), read.clone(), want.text.clone());
            if read.is_some() {
                emitted.extend(events.iter().map(|event| event.text().to_string()));
                report.check(
                    || what("events"),
                    Some(events.into_iter().map(wire_event).collect::<Vec<_>>()),
                    want.events.as_ref().map(|events| {
                        events
                            .iter()
                            .map(|event| match event {
                                WireEvent::Key(text) => WireEvent::Key(text.clone()),
                                WireEvent::Paste { paste } => WireEvent::Paste {
                                    paste: paste.clone(),
                                },
                            })
                            .collect()
                    }),
                );
                report.check(
                    || what("pending escape"),
                    Some(parser.has_pending_escape()),
                    want.pending_escape,
                );
            } else {
                report.check(|| what("events"), events.len(), 0);
            }
            report.check(|| what("deadline"), parser.flush_deadline(), want.deadline);
        }
        let final_flush = parser
            .flush_due(f64::INFINITY)
            .map(|event| event.text().to_string());
        report.check(
            || format!("sequence {number} final flush"),
            final_flush.clone(),
            sequence.final_flush,
        );
        emitted.extend(final_flush);
        report.check(
            || format!("sequence {number} leftover"),
            parser.flush_pending_escape(),
            sequence.leftover,
        );
        report.check(
            || format!("sequence {number} handler calls"),
            emitted.iter().map(|data| handler(data)).collect::<Vec<_>>(),
            sequence.handler,
        );
    }
    report.finish("input_parser");
}
