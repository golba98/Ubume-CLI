//! Replays the logo layout goldens dumped from the reference by `parity/ui/logo_layout.ts`.

use serde_json::{Value, json};
use ubume_core::config::settings::StartupLogoStyle;
use ubume_core::env::Env;
use ubume_core::env::Platform;
use ubume_testkit::{Report, load_golden};
use ubume_ui::render::logo_variants::{
    LOGO_COMPACT, LOGO_COMPACT_MIN_COLS, LOGO_COMPACT_MIN_ROWS, LOGO_LARGE, LOGO_LARGE_MIN_COLS,
    LOGO_LARGE_MIN_ROWS, LOGO_MEDIUM, LOGO_MEDIUM_MIN_COLS, LOGO_MEDIUM_MIN_ROWS, NO_LOGO,
    get_logo_width, select_logo_variant, select_logo_variant_for_viewport,
};
use ubume_ui::render::responsive_header::{
    HEADER_CONSTRAINTS, ResponsiveHeader, ResponsiveHeaderInput, compute_responsive_header,
};
use ubume_ui::render::startup_logo_layout::{
    BASE_STARTUP_LOGO_SIZE, COMPACT_STARTUP_MIN_WIDTH, MAX_LOGO_ROWS, MIN_LOGO_ROWS,
    MIN_METADATA_COLUMNS, StartupLogoLayoutInput, StartupLogoSize, select_startup_logo_size,
    startup_header_rows, startup_logo_budget, startup_metadata_offset, startup_metadata_top,
};
use ubume_ui::render::wordmark_art::{
    MAX_WORDMARK_ROWS, WORDMARK_COLUMNS, WORDMARK_ROWS, wordmark_art, wordmark_band,
};

/// A golden number: JSON numbers, or "NaN" / "Infinity" / "-Infinity".
fn num(value: &Value) -> f64 {
    match value {
        Value::Number(number) => number.as_f64().unwrap_or(f64::NAN),
        Value::String(text) => match text.as_str() {
            "Infinity" => f64::INFINITY,
            "-Infinity" => f64::NEG_INFINITY,
            _ => f64::NAN,
        },
        _ => f64::NAN,
    }
}

fn size(value: &Value) -> Option<StartupLogoSize> {
    if value.is_null() {
        return None;
    }
    Some(StartupLogoSize {
        columns: value["columns"].as_u64()? as u32,
        rows: value["rows"].as_u64()? as u32,
        gap: value["gap"].as_u64()? as u32,
    })
}

fn size_code(size: Option<StartupLogoSize>) -> Value {
    size.map_or(Value::Null, |size| {
        json!([size.columns, size.rows, size.gap])
    })
}

fn plan(result: &ResponsiveHeader) -> Value {
    json!([
        result.logo,
        size_code(result.size),
        result.arrangement,
        result.metadata_rows,
        result.metadata_width,
        result.top_rows,
        result.bottom_rows,
        result.total_rows,
    ])
}

fn style(value: &Value) -> StartupLogoStyle {
    StartupLogoStyle::from_id(value.as_str().unwrap_or("")).expect("style")
}

fn variant_name(logo: &[&str]) -> char {
    if logo == LOGO_LARGE {
        'L'
    } else if logo == LOGO_MEDIUM {
        'M'
    } else if logo == LOGO_COMPACT {
        'C'
    } else if logo.is_empty() {
        'N'
    } else {
        '?'
    }
}

#[test]
fn logo_variants_match_the_reference() {
    let golden: Value = load_golden("ui", "logo_layout.json");
    let mut report = Report::default();
    for case in golden["variants"].as_array().expect("variants") {
        let pairs: Vec<(String, String)> = case["env"]
            .as_object()
            .expect("env")
            .iter()
            .map(|(key, value)| (key.clone(), value.as_str().unwrap_or("").to_string()))
            .collect();
        let env = Env::from_pairs(Platform::Linux, pairs);
        let cols: Vec<f64> = case["cols"]
            .as_array()
            .expect("cols")
            .iter()
            .map(num)
            .collect();
        let rows: Vec<f64> = case["rows"]
            .as_array()
            .expect("rows")
            .iter()
            .map(num)
            .collect();
        let by_cols: String = cols
            .iter()
            .map(|cols| variant_name(select_logo_variant(*cols, &env)))
            .collect();
        report.check(
            || format!("{} by cols", case["env"]),
            by_cols.as_str(),
            case["byCols"].as_str().unwrap_or(""),
        );
        for (index, column) in cols.iter().enumerate() {
            let line: String = rows
                .iter()
                .map(|rows| variant_name(select_logo_variant_for_viewport(*column, *rows, &env)))
                .collect();
            report.check(
                || format!("{} viewport cols {column}", case["env"]),
                line.as_str(),
                case["byViewport"][index].as_str().unwrap_or(""),
            );
        }
    }
    let logos = &golden["logos"];
    let lines = |logo: &[&str]| json!(logo);
    report.check(|| "large".into(), lines(LOGO_LARGE), logos["large"].clone());
    report.check(
        || "medium".into(),
        lines(LOGO_MEDIUM),
        logos["medium"].clone(),
    );
    report.check(
        || "compact".into(),
        lines(LOGO_COMPACT),
        logos["compact"].clone(),
    );
    report.check(
        || "widths".into(),
        json!([
            get_logo_width(LOGO_LARGE),
            get_logo_width(LOGO_MEDIUM),
            get_logo_width(LOGO_COMPACT),
            get_logo_width(NO_LOGO)
        ]),
        logos["widths"].clone(),
    );
    let breakpoints: Vec<f64> = logos["breakpoints"]
        .as_array()
        .expect("breakpoints")
        .iter()
        .map(num)
        .collect();
    report.check(
        || "breakpoints".into(),
        vec![
            LOGO_LARGE_MIN_COLS,
            LOGO_MEDIUM_MIN_COLS,
            LOGO_COMPACT_MIN_COLS,
            LOGO_LARGE_MIN_ROWS,
            LOGO_MEDIUM_MIN_ROWS,
            LOGO_COMPACT_MIN_ROWS,
        ],
        breakpoints,
    );
    report.finish("logo variants");
}

#[test]
fn wordmark_helpers_match_the_reference() {
    let golden: Value = load_golden("ui", "logo_layout.json");
    let mut report = Report::default();
    let wordmark = &golden["wordmark"];
    report.check(
        || "constants".into(),
        json!([WORDMARK_COLUMNS, WORDMARK_ROWS, MAX_WORDMARK_ROWS]),
        json!([wordmark["columns"], wordmark["rows"], wordmark["maxRows"]]),
    );
    for case in wordmark["art"].as_array().expect("art") {
        let rows = num(&case["rows"]);
        let got = match wordmark_art(rows) {
            Ok(art) => json!({ "rows": case["rows"], "ok": art == LOGO_LARGE }),
            Err(message) => {
                json!({ "rows": case["rows"], "err": format!("RangeError: {message}") })
            }
        };
        report.check(|| format!("art {rows}"), got, case.clone());
    }
    for case in wordmark["bands"].as_array().expect("bands") {
        let (row, rows) = (num(&case[0]), num(&case[1]));
        report.check(
            || format!("band {row} of {rows}"),
            u64::from(wordmark_band(row, rows)),
            case[2].as_u64().unwrap_or(99),
        );
    }
    report.finish("wordmark helpers");
}

fn terminal(cols: f64, rows: f64) -> StartupLogoLayoutInput {
    StartupLogoLayoutInput {
        inner_width: cols - 3.0,
        terminal_rows: rows,
        available_rows: (rows - 1.0).max(10.0) - 5.0 - 2.0,
        metadata_rows: 3.0,
        previous: None,
    }
}

#[test]
fn compact_mark_sizes_match_the_reference() {
    let golden: Value = load_golden("ui", "logo_layout.json");
    let mut report = Report::default();
    for (index, line) in golden["sizeSweep"]
        .as_array()
        .expect("sweep")
        .iter()
        .enumerate()
    {
        let cols = (index + 1) as f64;
        let got: Vec<String> = (1..=100)
            .map(
                |rows| match select_startup_logo_size(&terminal(cols, rows as f64)) {
                    Some(size) => format!("{}.{}.{}", size.columns, size.rows, size.gap),
                    None => "-".to_string(),
                },
            )
            .collect();
        report.check(
            || format!("sweep cols {cols}"),
            got.join(",").as_str(),
            line.as_str().unwrap_or(""),
        );
    }
    for case in golden["sizeCases"].as_array().expect("sizeCases") {
        let input = &case["input"];
        let layout_input = StartupLogoLayoutInput {
            inner_width: num(&input[0]),
            terminal_rows: num(&input[1]),
            available_rows: num(&input[2]),
            metadata_rows: num(&input[3]),
            previous: size(&input[4]),
        };
        report.check(
            || format!("size {input}"),
            size_code(select_startup_logo_size(&layout_input)),
            case["size"].clone(),
        );
        report.check(
            || format!("budget {input}"),
            format!(
                "{:?}",
                startup_logo_budget(layout_input.inner_width, layout_input.terminal_rows)
            ),
            format!("{:?}", num(&case["budget"])),
        );
    }
    for case in golden["helpers"].as_array().expect("helpers") {
        let logo = size(&case[0]);
        let metadata_rows = case[1].as_u64().unwrap_or(0) as usize;
        report.check(
            || format!("helpers {case}"),
            json!([
                startup_header_rows(logo.map(StartupLogoSize::cells), metadata_rows),
                startup_metadata_top(logo.map(StartupLogoSize::cells), metadata_rows),
                startup_metadata_offset(logo)
            ]),
            json!([case[2], case[3], case[4]]),
        );
    }
    let constants = &golden["layoutConstants"];
    report.check(
        || "layout constants".into(),
        json!([
            BASE_STARTUP_LOGO_SIZE,
            COMPACT_STARTUP_MIN_WIDTH,
            MIN_METADATA_COLUMNS,
            MIN_LOGO_ROWS,
            MAX_LOGO_ROWS
        ])
        .to_string(),
        json!([
            constants["base"],
            num(&constants["minWidth"]),
            constants["minMetadata"],
            constants["minRows"],
            constants["maxRows"]
        ])
        .to_string(),
    );
    report.finish("compact mark sizes");
}

#[test]
fn hostile_header_allocations_match_the_reference() {
    let golden: Value = load_golden("ui", "logo_layout.json");
    let mut report = Report::default();
    let constraints = &golden["headerConstraints"];
    report.check(
        || "constraints".into(),
        json!([
            HEADER_CONSTRAINTS.reference_columns,
            HEADER_CONSTRAINTS.reference_rows,
            HEADER_CONSTRAINTS.metadata_columns,
            HEADER_CONSTRAINTS.content_reserve_rows,
            HEADER_CONSTRAINTS.minimum_wordmark_rows,
            HEADER_CONSTRAINTS.classic_content_reserve_rows,
            HEADER_CONSTRAINTS.overlay_content_reserve_rows,
            HEADER_CONSTRAINTS.default_composer_rows,
            HEADER_CONSTRAINTS.viewport_gutter_rows,
            HEADER_CONSTRAINTS.live_safety_rows,
        ]),
        json!([
            constraints["referenceColumns"],
            constraints["referenceRows"],
            constraints["metadataColumns"],
            constraints["contentReserveRows"],
            constraints["minimumWordmarkRows"],
            constraints["classicContentReserveRows"],
            constraints["overlayContentReserveRows"],
            constraints["defaultComposerRows"],
            constraints["viewportGutterRows"],
            constraints["liveSafetyRows"],
        ]),
    );
    for case in golden["headerCases"].as_array().expect("headerCases") {
        let input = &case["input"];
        let header_input = ResponsiveHeaderInput {
            inner_width: num(&input[0]),
            terminal_rows: num(&input[1]),
            available_rows: num(&input[2]),
            metadata_rows: num(&input[3]),
            style: style(&input[4]),
            previous: size(&input[5]),
            hide_logo: input[6].as_bool().unwrap_or(false),
        };
        report.check(
            || format!("header {input}"),
            plan(&compute_responsive_header(&header_input)),
            case["plan"].clone(),
        );
    }
    report.finish("hostile header allocations");
}

#[test]
fn header_allocations_for_every_terminal_size_match_the_reference() {
    let mut report = Report::default();
    for name in ["normal", "minimal", "simple"] {
        let golden: Value = load_golden("ui", &format!("logo_header_{name}.json"));
        let style = style(&golden["style"]);
        for case in golden["sizes"].as_array().expect("sizes") {
            let input = ResponsiveHeaderInput {
                inner_width: num(&case[2]),
                terminal_rows: num(&case[1]),
                available_rows: num(&case[3]),
                metadata_rows: num(&case[4]),
                style,
                previous: None,
                hide_logo: false,
            };
            let first = compute_responsive_header(&input);
            report.check(
                || format!("{name} {}x{}", case[0], case[1]),
                plan(&first),
                case[5].clone(),
            );
            let again = compute_responsive_header(&ResponsiveHeaderInput {
                previous: first.size,
                ..input
            });
            report.check(
                || format!("{name} {}x{} again", case[0], case[1]),
                plan(&again),
                case[6].clone(),
            );
        }
    }
    report.finish("header allocations by terminal size");
}
