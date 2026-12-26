//! Replays the markdown row goldens dumped from the reference by `parity/ui/cards_markdown.ts`
//! (`cards_markdown_<n>.json`): generated documents parsed by the Rust parser and laid out at
//! every width from 1 to 160. Every case is built with fresh caches and again with one warm
//! cache shared by the whole corpus; both must give the reference's rows.

use serde_json::{Value, json};
use ubume_testkit::{Report, golden_dir, load_golden};
use ubume_text::width;
use ubume_ui::render::markdown_parser::{MarkdownOptions, MarkdownParser};
use ubume_ui::rows::Span;
use ubume_ui::timeline::measure::markdown_rows::{
    MarkdownRowCaches, MarkdownRowOptions, build_markdown_rows,
};

fn flag(value: Option<bool>) -> char {
    match value {
        None => '-',
        Some(false) => '0',
        Some(true) => '1',
    }
}

fn tone_name<T: serde::Serialize>(tone: Option<T>) -> String {
    tone.and_then(|tone| serde_json::to_value(tone).ok())
        .and_then(|value| value.as_str().map(str::to_string))
        .unwrap_or_default()
}

fn encode_span(span: &Span) -> Value {
    let style = format!(
        "{}|{}|{}{}{}{}",
        tone_name(span.tone),
        tone_name(span.background_tone),
        flag(span.bold),
        flag(span.italic),
        flag(span.underline),
        flag(span.strikethrough)
    );
    if style == "||----" {
        json!([span.text])
    } else {
        json!([span.text, style])
    }
}

fn encode(rows: &[Vec<Span>]) -> Value {
    Value::Array(
        rows.iter()
            .map(|row| Value::Array(row.iter().map(encode_span).collect()))
            .collect(),
    )
}

/// Every case of every `cards_markdown_<n>.json` file.
fn cases() -> Vec<Value> {
    let mut cases = Vec::new();
    for part in 0.. {
        let name = format!("cards_markdown_{part}.json");
        if !golden_dir("ui").join(&name).exists() {
            break;
        }
        let golden: Value = load_golden("ui", &name);
        cases.extend(golden["cases"].as_array().cloned().unwrap_or_default());
    }
    assert!(cases.len() > 2000, "markdown goldens are missing");
    cases
}

struct Case {
    source: String,
    streaming: bool,
    bright: bool,
    width: usize,
}

fn case_of(value: &Value) -> Case {
    Case {
        source: value["source"].as_str().unwrap_or("").to_string(),
        streaming: value["streaming"].as_bool().unwrap_or(false),
        bright: value["bright"].as_bool().unwrap_or(false),
        width: value["width"].as_u64().unwrap_or(0) as usize,
    }
}

fn build(
    parser: &mut MarkdownParser,
    caches: &mut MarkdownRowCaches,
    case: &Case,
) -> Vec<Vec<Span>> {
    let segments = parser.parse_markdown(
        &case.source,
        MarkdownOptions {
            streaming: case.streaming,
            cache_key: None,
        },
    );
    build_markdown_rows(
        caches,
        &segments,
        case.width,
        MarkdownRowOptions {
            bright_headings: case.bright,
        },
    )
}

#[test]
fn markdown_rows_match_the_reference_with_fresh_and_warm_caches() {
    let mut report = Report::default();
    let mut warm_parser = MarkdownParser::new();
    let mut warm = MarkdownRowCaches::new();
    let cases = cases();
    for value in &cases {
        let case = case_of(value);
        let fresh = build(
            &mut MarkdownParser::new(),
            &mut MarkdownRowCaches::new(),
            &case,
        );
        report.check(
            || format!("fresh {:?} at {}", case.source, case.width),
            encode(&fresh),
            value["rows"].clone(),
        );
        let cached = build(&mut warm_parser, &mut warm, &case);
        report.check(
            || format!("warm {:?} at {}", case.source, case.width),
            encode(&cached),
            value["rows"].clone(),
        );
    }
    // A second pass over the warm caches, now full of hits and evictions.
    for value in cases.iter().rev() {
        let case = case_of(value);
        let cached = build(&mut warm_parser, &mut warm, &case);
        report.check(
            || format!("warm again {:?} at {}", case.source, case.width),
            encode(&cached),
            value["rows"].clone(),
        );
    }
    report.finish("markdown rows");
}

#[test]
fn rendered_block_rows_fill_the_width_and_separators_stay_empty() {
    let mut parser = MarkdownParser::new();
    let mut caches = MarkdownRowCaches::new();
    let mut checked = 0;
    for value in cases() {
        let case = case_of(&value);
        // Below ten columns a wide character can be wider than a hanging indent's body.
        if case.width < 10 {
            continue;
        }
        for row in build(&mut parser, &mut caches, &case) {
            let text: String = row.iter().map(|span| span.text.as_str()).collect();
            if text.is_empty() {
                assert_eq!(row, vec![Span::plain("")], "{:?}", case.source);
                continue;
            }
            assert_eq!(width(&text), case.width, "{text:?} in {:?}", case.source);
            checked += 1;
        }
    }
    assert!(checked > 10_000);
}
