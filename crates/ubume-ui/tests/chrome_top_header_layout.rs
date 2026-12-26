//! Replays the header layout goldens dumped by `parity/ui/chrome_top_header_layout.ts`: the
//! arrangement, logo and measured rows for every layout, setting, budget and environment
//! switch, and the workspace label shortening.

use std::collections::BTreeMap;

use serde::Deserialize;
use serde_json::Value;
use ubume_core::config::settings::HeaderConfig;
use ubume_core::env::{Env, Platform};
use ubume_testkit::{Report, load_golden};
use ubume_ui::chrome::top_header::{
    HEADER_WORDMARK_LINES, HeaderHeroLayout, get_header_hero_layout, measure_top_header_rows,
    select_header_logo, shorten_header_workspace_label,
};
use ubume_ui::layout::{Layout, LayoutMode};
use ubume_ui::render::logo_variants::{LOGO_COMPACT, LOGO_LARGE};

/// A number written by the parity script: JSON numbers, `"NaN"` and the infinities as
/// strings, and `null` for an argument left out.
pub fn number(value: &Value) -> Option<f64> {
    match value {
        Value::Null => None,
        Value::Number(number) => number.as_f64(),
        Value::String(text) => Some(match text.as_str() {
            "NaN" => f64::NAN,
            "Infinity" => f64::INFINITY,
            "-Infinity" => f64::NEG_INFINITY,
            other => panic!("not a number: {other}"),
        }),
        other => panic!("not a number: {other}"),
    }
}

#[derive(Deserialize)]
struct LayoutJson {
    cols: usize,
    rows: usize,
    mode: String,
}

impl LayoutJson {
    fn layout(&self) -> Layout {
        Layout {
            cols: self.cols,
            rows: self.rows,
            mode: match self.mode.as_str() {
                "compact" => LayoutMode::Compact,
                "regular" => LayoutMode::Regular,
                "expanded" => LayoutMode::Expanded,
                other => panic!("unknown layout mode {other}"),
            },
        }
    }
}

#[derive(Deserialize, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
struct HeroJson {
    mode: String,
    top_margin_rows: usize,
    bottom_margin_rows: usize,
    metadata_gap_columns: usize,
    metadata_gap_rows: usize,
    logo_rows: usize,
    metadata_rows: usize,
    compact_hint_rows: usize,
    total_rows: usize,
}

impl From<HeaderHeroLayout> for HeroJson {
    fn from(hero: HeaderHeroLayout) -> HeroJson {
        HeroJson {
            mode: hero.mode.id().to_string(),
            top_margin_rows: hero.top_margin_rows,
            bottom_margin_rows: hero.bottom_margin_rows,
            metadata_gap_columns: hero.metadata_gap_columns,
            metadata_gap_rows: hero.metadata_gap_rows,
            logo_rows: hero.logo_rows,
            metadata_rows: hero.metadata_rows,
            compact_hint_rows: hero.compact_hint_rows,
            total_rows: hero.total_rows,
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct HeroCase {
    layout: LayoutJson,
    header_config: Option<HeaderConfig>,
    has_update: Option<bool>,
    available_rows: Value,
    available_columns: Value,
    metadata_rows: Option<usize>,
    env: BTreeMap<String, String>,
    hero: HeroJson,
    measured: usize,
    logo: String,
}

#[derive(Deserialize)]
struct ShortenCase {
    label: String,
    width: Value,
    output: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Golden {
    wordmark_lines: Vec<String>,
    defaults: HeaderConfig,
    hero_cases: Vec<HeroCase>,
    shorten_cases: Vec<ShortenCase>,
}

fn logo_name(logo: &[&str]) -> &'static str {
    if logo.is_empty() {
        "none"
    } else if logo == LOGO_LARGE {
        "large"
    } else if logo == LOGO_COMPACT {
        "compact"
    } else {
        "unexpected"
    }
}

#[test]
fn header_layout_functions_match_the_reference() {
    let golden: Golden = load_golden("ui", "chrome_top_header_layout.json");
    let mut report = Report::default();
    report.check(
        || "wordmark lines".to_string(),
        HEADER_WORDMARK_LINES
            .iter()
            .map(|line| line.to_string())
            .collect::<Vec<_>>(),
        golden.wordmark_lines.clone(),
    );
    report.check(
        || "header defaults".to_string(),
        HeaderConfig::default(),
        golden.defaults,
    );
    for (index, case) in golden.hero_cases.iter().enumerate() {
        let layout = case.layout.layout();
        let config = case.header_config.unwrap_or_default();
        let has_update = case.has_update.unwrap_or(false);
        let rows = number(&case.available_rows);
        let columns = number(&case.available_columns);
        let env = Env::from_pairs(Platform::Linux, case.env.iter());
        let what = |part: &str| {
            format!(
                "case {index} {part}: {}x{} {} config {:?} update {has_update} rows {:?} columns {:?} env {:?}",
                layout.cols,
                layout.rows,
                case.layout.mode,
                case.header_config,
                case.available_rows,
                case.available_columns,
                case.env
            )
        };
        report.check(
            || what("hero"),
            HeroJson::from(get_header_hero_layout(
                &layout, &config, has_update, rows, columns, &env,
            )),
            HeroJson {
                mode: case.hero.mode.clone(),
                ..case.hero
            },
        );
        report.check(
            || what("measured"),
            measure_top_header_rows(&layout, &config, has_update, rows, columns, &env),
            case.measured,
        );
        report.check(
            || what("logo"),
            logo_name(select_header_logo(
                &layout,
                rows,
                case.metadata_rows.unwrap_or(4),
                columns,
                &env,
            )),
            case.logo.as_str(),
        );
    }
    for case in &golden.shorten_cases {
        let width = number(&case.width).expect("a width");
        report.check(
            || format!("shorten {:?} to {:?}", case.label, case.width),
            shorten_header_workspace_label(&case.label, width),
            case.output.clone(),
        );
    }
    report.finish("header layout");
}
