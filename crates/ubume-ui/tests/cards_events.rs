//! Replays the event-row goldens dumped from the reference by `parity/ui/cards_events.ts`:
//! the verbose file-scan card, the action-required card, standalone shell, error and system
//! events (`cards_events.json`) and the startup intro (`cards_intro.json`). Rows are compared
//! whole, through the lossless compact encoding the script writes.

use serde_json::{Value, json};
use ubume_core::config::settings::{StartupHeaderMiddleLine, StartupLogoStyle};
use ubume_core::env::{Env, Platform};
use ubume_json::Tri;
use ubume_testkit::{Report, load_golden};
use ubume_text::width;
use ubume_ui::layout::{LayoutMode, StartupHeaderMode};
use ubume_ui::render::responsive_header::ResponsiveHeader;
use ubume_ui::render::startup_logo_layout::StartupLogoSize;
use ubume_ui::rows::{Row, Span};
use ubume_ui::timeline::measure::cards::TurnRenderItem;
use ubume_ui::timeline::measure::event_rows::{
    EventRenderTimelineItem, build_action_required_rows, build_file_scan_rows, build_intro_rows,
    build_standalone_event_rows,
};
use ubume_ui::timeline::measure::startup_branding_rows::{IntroDetails, IntroRenderTimelineItem};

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

fn encode_rows(rows: &[Row]) -> Value {
    Value::Array(
        rows.iter()
            .map(|row| {
                let spans: Vec<Value> = row.spans.iter().map(encode_span).collect();
                let mut encoded = vec![json!(row.key), Value::Array(spans)];
                if let Some(frame) = &row.frame {
                    encoded.push(json!([frame.id, tone_name(Some(frame.role))]));
                }
                Value::Array(encoded)
            })
            .collect(),
    )
}

fn row_width(row: &Row) -> usize {
    row.spans.iter().map(|span| width(&span.text)).sum()
}

fn turn_item(value: &Value, runtime: &Value) -> TurnRenderItem {
    let mut value = value.clone();
    if let Some(run) = value
        .pointer_mut("/item/run")
        .and_then(Value::as_object_mut)
    {
        run.insert("runtime".into(), runtime.clone());
    }
    serde_json::from_value(value).expect("turn item")
}

fn tri_text(intro: &Value, key: &str) -> Tri<String> {
    match intro.get(key) {
        None => Tri::Absent,
        Some(Value::Null) => Tri::Null,
        Some(value) => Tri::Value(value.as_str().unwrap_or("").to_string()),
    }
}

fn intro_item(value: &Value) -> IntroRenderTimelineItem {
    let intro = &value["intro"];
    let text = |key: &str| intro[key].as_str().unwrap_or("").to_string();
    IntroRenderTimelineItem {
        key: text_of(&value["key"]),
        padded: value["padded"].as_bool().unwrap_or(false),
        intro: IntroDetails {
            version: text("version"),
            layout_mode: match intro["layoutMode"].as_str() {
                Some("compact") => LayoutMode::Compact,
                Some("regular") => LayoutMode::Regular,
                _ => LayoutMode::Expanded,
            },
            startup_header_mode: match intro["startupHeaderMode"].as_str() {
                Some("large") => Some(StartupHeaderMode::Large),
                Some("compact") => Some(StartupHeaderMode::Compact),
                Some("tiny") => Some(StartupHeaderMode::Tiny),
                _ => None,
            },
            auth_label: text("authLabel"),
            workspace_label: text("workspaceLabel"),
            provider_label: tri_text(intro, "providerLabel"),
            model_label: tri_text(intro, "modelLabel"),
            middle_line: intro["middleLine"]
                .as_str()
                .and_then(StartupHeaderMiddleLine::from_id),
            startup_model_label: tri_text(intro, "startupModelLabel"),
            usage_label: tri_text(intro, "usageLabel"),
            workspace_path: tri_text(intro, "workspacePath"),
            logo_style: intro["logoStyle"]
                .as_str()
                .and_then(StartupLogoStyle::from_id),
            logo_size: match intro.get("logoSize") {
                None => Tri::Absent,
                Some(Value::Null) => Tri::Null,
                Some(size) => Tri::Value(
                    serde_json::from_value::<StartupLogoSize>(size.clone()).expect("size"),
                ),
            },
            header_layout: intro.get("headerLayout").map(|layout| {
                serde_json::from_value::<ResponsiveHeader>(layout.clone()).expect("layout")
            }),
        },
    }
}

fn text_of(value: &Value) -> String {
    value.as_str().unwrap_or("").to_string()
}

fn env_of(value: &Value) -> Env {
    let pairs: Vec<(String, String)> = value
        .as_object()
        .map(|object| {
            object
                .iter()
                .map(|(name, value)| (name.clone(), text_of(value)))
                .collect()
        })
        .unwrap_or_default();
    Env::from_pairs(Platform::Linux, pairs)
}

fn width_of(case: &Value) -> usize {
    case["width"].as_u64().unwrap_or(0) as usize
}

#[test]
fn event_rows_match_the_reference() {
    let golden: Value = load_golden("ui", "cards_events.json");
    let runtime = &golden["runRuntime"];
    let mut report = Report::default();

    for case in golden["fileScan"].as_array().expect("file scan") {
        let item = turn_item(&case["item"], runtime);
        let width = width_of(case);
        report.check(
            || format!("file scan {} at {width}", case["item"]),
            encode_rows(&build_file_scan_rows(&item, width)),
            case["rows"].clone(),
        );
    }

    for case in golden["actionRequired"]
        .as_array()
        .expect("action required")
    {
        let item = turn_item(&case["item"], runtime);
        let width = width_of(case);
        report.check(
            || format!("action required {} at {width}", case["item"]),
            encode_rows(&build_action_required_rows(&item, width)),
            case["rows"].clone(),
        );
    }

    for case in golden["standalone"].as_array().expect("standalone") {
        let item: EventRenderTimelineItem =
            serde_json::from_value(case["item"].clone()).expect("event item");
        let width = width_of(case);
        report.check(
            || format!("standalone {} at {width}", case["item"]),
            encode_rows(&build_standalone_event_rows(&item, width)),
            case["rows"].clone(),
        );
    }

    report.finish("event rows");
}

#[test]
fn intro_rows_match_the_reference() {
    let golden: Value = load_golden("ui", "cards_intro.json");
    let mut report = Report::default();
    for case in golden["intro"].as_array().expect("intro") {
        let item = intro_item(&case["item"]);
        let width = width_of(case);
        let env = env_of(&case["env"]);
        let want = match case.get("error") {
            Some(error) => Err(text_of(error)),
            None => Ok(case["rows"].clone()),
        };
        report.check(
            || format!("intro {} at {width} with {}", case["item"], case["env"]),
            build_intro_rows(&item, width, &env).map(|rows| encode_rows(&rows)),
            want,
        );
    }
    report.finish("intro rows");
}

#[test]
fn file_scan_cards_land_on_the_declared_width() {
    let golden: Value = load_golden("ui", "cards_events.json");
    let runtime = &golden["runRuntime"];
    for case in golden["fileScan"].as_array().expect("file scan") {
        let declared = width_of(case);
        if declared < 5 {
            continue;
        }
        let item = turn_item(&case["item"], runtime);
        for row in build_file_scan_rows(&item, declared) {
            assert_eq!(row_width(&row), declared, "{}", row.key);
        }
    }
}

#[test]
fn action_required_cards_land_on_the_declared_width_when_the_title_fits() {
    let golden: Value = load_golden("ui", "cards_events.json");
    let runtime = &golden["runRuntime"];
    let mut checked = 0;
    for case in golden["actionRequired"]
        .as_array()
        .expect("action required")
    {
        let declared = width_of(case);
        let item = turn_item(&case["item"], runtime);
        let title = format!("[{}] ACTION REQUIRED", item.item.turn_index);
        // The title and label rows are not cut, and a wide character cannot be split to fit
        // a one-column line: below these widths the reference's card is wider too.
        if declared < 5 || width(&title) + 2 >= declared - 4 || declared - 4 < 21 {
            continue;
        }
        for row in build_action_required_rows(&item, declared) {
            assert_eq!(row_width(&row), declared, "{} in {}", row.key, case["item"]);
            checked += 1;
        }
    }
    assert!(checked > 500);
}

#[test]
fn a_turn_without_a_question_or_run_has_no_event_rows() {
    let golden: Value = load_golden("ui", "cards_events.json");
    let runtime = &golden["runRuntime"];
    let mut item = turn_item(&golden["actionRequired"][0]["item"], runtime);
    item.render_state.question = None;
    assert!(build_action_required_rows(&item, 80).is_empty());
    item.render_state.question = Some(String::new());
    assert!(build_action_required_rows(&item, 80).is_empty());
    item.item.run = None;
    assert!(build_file_scan_rows(&item, 80).is_empty());
}
