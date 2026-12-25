//! Replays the picker viewport goldens dumped by `parity/ui/panels_generic_viewport.ts`: an
//! exhaustive sweep over small lists and budgets, and a corpus of hostile measurements.

use serde::Deserialize;
use serde_json::Value;
use ubume_testkit::{Report, load_golden};
use ubume_ui::panels::responsive_picker_viewport::{
    PickerViewport, PickerViewportOptions, calculate_responsive_picker_viewport,
};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Ranges {
    item_count: [i64; 2],
    selected_index: [i64; 2],
    available_rows: [i64; 2],
    chrome_rows: [i64; 2],
    scroll_offset: [i64; 2],
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Out {
    start: f64,
    end: f64,
    capacity: f64,
    selected_index: f64,
    has_overflow: bool,
    hidden_above: f64,
    hidden_below: f64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Case {
    item_count: Value,
    selected_index: Value,
    available_rows: Value,
    chrome_rows: Value,
    scroll_offset: Value,
    out: Out,
}

#[derive(Deserialize)]
struct Golden {
    ranges: Ranges,
    sweep: String,
    cases: Vec<Case>,
}

/// A number as the script wrote it: non-finite values are strings.
fn number(value: &Value) -> f64 {
    match value {
        Value::Number(number) => number.as_f64().unwrap_or(f64::NAN),
        Value::String(text) => match text.as_str() {
            "Infinity" => f64::INFINITY,
            "-Infinity" => f64::NEG_INFINITY,
            _ => f64::NAN,
        },
        _ => panic!("unexpected value {value}"),
    }
}

fn range(bounds: [i64; 2]) -> std::ops::RangeInclusive<i64> {
    bounds[0]..=bounds[1]
}

fn encode(viewport: &PickerViewport) -> String {
    let digit = |value: usize| char::from_digit(value as u32, 36).unwrap_or('?');
    [
        digit(viewport.start),
        digit(viewport.end),
        digit(viewport.capacity),
        digit(viewport.selected_index),
        if viewport.has_overflow { '1' } else { '0' },
        digit(viewport.hidden_above),
        digit(viewport.hidden_below),
    ]
    .iter()
    .collect()
}

#[test]
fn picker_viewport_matches_the_reference() {
    let golden: Golden = load_golden("ui", "panels_generic_viewport.json");
    let mut report = Report::default();
    let want: Vec<char> = golden.sweep.chars().collect();
    let mut position = 0;
    let ranges = &golden.ranges;
    for item_count in range(ranges.item_count) {
        for selected_index in range(ranges.selected_index) {
            for available_rows in range(ranges.available_rows) {
                for chrome_rows in range(ranges.chrome_rows) {
                    for scroll_offset in range(ranges.scroll_offset) {
                        let viewport =
                            calculate_responsive_picker_viewport(PickerViewportOptions {
                                item_count: item_count as f64,
                                selected_index: selected_index as f64,
                                available_rows: available_rows as f64,
                                chrome_rows: chrome_rows as f64,
                                scroll_offset: Some(scroll_offset as f64),
                            });
                        let expected: String = want
                            .get(position..position + 7)
                            .map(|slice| slice.iter().collect())
                            .unwrap_or_default();
                        position += 7;
                        report.check(
                            || {
                                format!(
                                    "sweep {item_count} {selected_index} {available_rows} \
                                     {chrome_rows} {scroll_offset}"
                                )
                            },
                            encode(&viewport),
                            expected,
                        );
                    }
                }
            }
        }
    }
    report.check(|| "sweep length".to_string(), position, want.len());
    for (index, case) in golden.cases.iter().enumerate() {
        let options = PickerViewportOptions {
            item_count: number(&case.item_count),
            selected_index: number(&case.selected_index),
            available_rows: number(&case.available_rows),
            chrome_rows: number(&case.chrome_rows),
            scroll_offset: (!case.scroll_offset.is_null()).then(|| number(&case.scroll_offset)),
        };
        let got = calculate_responsive_picker_viewport(options);
        let out = &case.out;
        report.check(
            || format!("case {index} {options:?}"),
            (
                got.start as f64,
                got.end as f64,
                got.capacity as f64,
                got.selected_index as f64,
                got.has_overflow,
                got.hidden_above as f64,
                got.hidden_below as f64,
            ),
            (
                out.start,
                out.end,
                out.capacity,
                out.selected_index,
                out.has_overflow,
                out.hidden_above,
                out.hidden_below,
            ),
        );
    }
    report.finish("panels_generic_viewport");
}
