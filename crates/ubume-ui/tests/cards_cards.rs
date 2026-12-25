//! Replays the bordered-card goldens dumped from the reference by `parity/ui/cards_cards.ts`:
//! dash cards, the live window's elision row, panels, the user prompt card, shell failure
//! excerpts and the impact summary. Also checks that card borders land on the declared width
//! wherever the reference makes them.

use serde_json::Value;
use ubume_core::session::types::ShellEvent;
use ubume_testkit::{Report, load_golden};
use ubume_text::width;
use ubume_ui::rows::{Row, Span, Tone};
use ubume_ui::timeline::measure::cards::{
    DashCardParams, PanelParams, TurnRenderItem, build_dash_card_rows, build_frame_elision_row,
    build_impact_summary_rows, build_panel_rows, build_user_input_rows, get_shell_failure_excerpt,
};

fn rows(value: &Value) -> Vec<Row> {
    serde_json::from_value(value.clone()).expect("rows")
}

fn spans(value: &Value) -> Vec<Vec<Span>> {
    serde_json::from_value(value.clone()).expect("content rows")
}

fn tone(value: &Value) -> Option<Tone> {
    serde_json::from_value(value.clone()).ok()
}

fn text(value: &Value) -> Option<&str> {
    value.as_str()
}

fn row_width(row: &Row) -> usize {
    row.spans.iter().map(|span| width(&span.text)).sum()
}

/// A turn item from the golden with the shared runtime put back into its run.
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

fn dash_rows(params: &Value) -> Vec<Row> {
    let content = spans(&params["contentRows"]);
    build_dash_card_rows(&DashCardParams {
        key_prefix: text(&params["keyPrefix"]).unwrap_or(""),
        width: params["width"].as_u64().unwrap_or(0) as usize,
        title: text(&params["title"]).unwrap_or(""),
        right_badge: text(&params["rightBadge"]),
        border_tone: tone(&params["borderTone"]),
        title_tone: tone(&params["titleTone"]),
        badge_tone: tone(&params["badgeTone"]),
        content_rows: &content,
    })
}

fn panel_rows(params: &Value) -> Vec<Row> {
    let content = spans(&params["contentRows"]);
    build_panel_rows(&PanelParams {
        key_prefix: text(&params["keyPrefix"]).unwrap_or(""),
        width: params["width"].as_u64().unwrap_or(0) as usize,
        title: text(&params["title"]).unwrap_or(""),
        right_title: text(&params["rightTitle"]),
        content_rows: &content,
    })
}

#[test]
fn card_rows_match_the_reference() {
    let golden: Value = load_golden("ui", "cards_cards.json");
    let runtime = &golden["runRuntime"];
    let mut report = Report::default();
    report.check(
        || "width of a border sample".into(),
        width("╭── ⋯ ╮") as u64,
        golden["widthCheck"].as_u64().unwrap_or(0),
    );

    for case in golden["dash"].as_array().expect("dash") {
        report.check(
            || format!("dash card {}", case["params"]),
            dash_rows(&case["params"]),
            rows(&case["rows"]),
        );
    }

    for case in golden["elision"].as_array().expect("elision") {
        let row: Row = serde_json::from_value(case["row"].clone()).expect("row");
        let hidden = case["hiddenRows"].as_u64().unwrap_or(0) as usize;
        report.check(
            || format!("elision of {} hiding {hidden}", case["row"]),
            build_frame_elision_row(&row, hidden),
            serde_json::from_value(case["elided"].clone()).expect("elided"),
        );
    }

    for case in golden["panels"].as_array().expect("panels") {
        report.check(
            || format!("panel {}", case["params"]),
            panel_rows(&case["params"]),
            rows(&case["rows"]),
        );
    }

    for case in golden["userInput"].as_array().expect("user input") {
        let item = turn_item(&case["item"], runtime);
        let width = case["item"]["width"].as_u64().unwrap_or(0) as usize;
        report.check(
            || format!("user input {} at {width}", case["item"]),
            build_user_input_rows(&item, width),
            rows(&case["rows"]),
        );
    }

    for case in golden["impact"].as_array().expect("impact") {
        let item = turn_item(&case["item"], runtime);
        let width = case["item"]["width"].as_u64().unwrap_or(0) as usize;
        report.check(
            || format!("impact {} at {width}", case["item"]),
            build_impact_summary_rows(&item, width),
            rows(&case["rows"]),
        );
    }

    for case in golden["excerpts"].as_array().expect("excerpts") {
        let event: ShellEvent = serde_json::from_value(case["event"].clone()).expect("event");
        let excerpt: Vec<String> =
            serde_json::from_value(case["excerpt"].clone()).expect("excerpt");
        report.check(
            || format!("excerpt of {}", case["event"]),
            get_shell_failure_excerpt(&event),
            excerpt,
        );
    }

    report.finish("cards");
}

#[test]
fn dash_card_borders_land_on_the_declared_width() {
    let golden: Value = load_golden("ui", "cards_cards.json");
    let mut checked = 0;
    for case in golden["dash"].as_array().expect("dash") {
        let declared = case["params"]["width"].as_u64().unwrap_or(0) as usize;
        let built = dash_rows(&case["params"]);
        // Narrower than five columns the card is built at four and its content rows hold
        // one column of content, as in the reference.
        if declared >= 5 {
            for row in &built {
                assert_eq!(
                    row_width(row),
                    declared,
                    "{} in {}",
                    row.key,
                    case["params"]
                );
                checked += 1;
            }
        } else {
            for row in &built {
                assert!(row_width(row) <= 5, "{} in {}", row.key, case["params"]);
            }
        }
    }
    assert!(checked > 1000);
}

#[test]
fn panel_borders_land_on_the_declared_width_when_the_titles_fit() {
    let golden: Value = load_golden("ui", "cards_cards.json");
    for case in golden["panels"].as_array().expect("panels") {
        let params = &case["params"];
        let declared = (params["width"].as_u64().unwrap_or(0) as usize).max(10);
        let title = text(&params["title"]).unwrap_or("");
        let right = text(&params["rightTitle"]).filter(|title| !title.is_empty());
        let labels = width(&format!(" {title} ")) + right.map_or(0, |r| width(&format!(" {r} ")));
        let built = panel_rows(params);
        for (index, row) in built.iter().enumerate() {
            if index == 0 && labels + 3 > declared {
                // The reference does not cut the top border's titles.
                assert_eq!(row_width(row), labels + 3, "{}", row.key);
            } else {
                assert_eq!(row_width(row), declared, "{} in {params}", row.key);
            }
        }
    }
}

#[test]
fn user_prompt_cards_land_on_the_declared_width() {
    let golden: Value = load_golden("ui", "cards_cards.json");
    let runtime = &golden["runRuntime"];
    for case in golden["userInput"].as_array().expect("user input") {
        let declared = case["item"]["width"].as_u64().unwrap_or(0) as usize;
        if declared < 5 {
            continue;
        }
        let item = turn_item(&case["item"], runtime);
        for row in build_user_input_rows(&item, declared) {
            assert_eq!(row_width(&row), declared, "{}", row.key);
        }
    }
}

#[test]
fn elision_rows_say_how_many_rows_were_hidden() {
    let top = &build_dash_card_rows(&DashCardParams {
        key_prefix: "card",
        width: 30,
        title: "PROMPT",
        right_badge: None,
        border_tone: Some(Tone::BorderActive),
        title_tone: None,
        badge_tone: None,
        content_rows: &[],
    })[0];
    let one = build_frame_elision_row(top, 1);
    let text: String = one.spans.iter().map(|span| span.text.as_str()).collect();
    assert_eq!(text, "│ ⋯ 1 row hidden             │");
    assert_eq!(one.key, "card-top-elided");
    assert_eq!(one.spans[0].tone, Some(Tone::BorderActive));
    let many = build_frame_elision_row(top, 12);
    let text: String = many.spans.iter().map(|span| span.text.as_str()).collect();
    assert!(text.contains("⋯ 12 rows hidden"));
    // Too narrow for the words: only the count is shown.
    let narrow = &build_dash_card_rows(&DashCardParams {
        key_prefix: "narrow",
        width: 10,
        title: "x",
        right_badge: None,
        border_tone: None,
        title_tone: None,
        badge_tone: None,
        content_rows: &[],
    })[0];
    let text: String = build_frame_elision_row(narrow, 12)
        .spans
        .iter()
        .map(|span| span.text.as_str())
        .collect();
    assert_eq!(text, "│ ⋯ 12   │");
}

/// The reference checks that the (unmounted) React prompt card's top border stays closed at
/// the top-right corner across a resize; the measured card must hold the same.
#[test]
fn prompt_card_top_border_stays_closed_at_the_top_right_corner_across_widths() {
    let golden: Value = load_golden("ui", "cards_cards.json");
    let runtime = &golden["runRuntime"];
    let mut item = turn_item(&golden["userInput"][0]["item"], runtime);
    if let Some(user) = item.item.user.as_mut() {
        user.prompt = "Do work".into();
    }
    for declared in [80, 56, 78, 54] {
        let rows = build_user_input_rows(&item, declared);
        let top: String = rows[0]
            .spans
            .iter()
            .map(|span| span.text.as_str())
            .collect();
        assert!(top.starts_with("╭── PROMPT"), "{top}");
        assert!(top.ends_with("──╮"), "{top}");
        assert!(!top.ends_with(" ──╮"), "{top}");
        assert_eq!(width(&top), declared);
    }
}
