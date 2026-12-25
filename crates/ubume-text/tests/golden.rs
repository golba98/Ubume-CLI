//! Replays goldens dumped from the TypeScript reference by `parity/text/dump.ts`.

use serde::Deserialize;
use ubume_text::{
    BreakType, clamp_text, clamp_visual, format_duration, js, normalize_line_breaks,
    split_at_column, string_width, strip_attachment_ids, title_from_text, units, width,
    wrap_command, wrap_rows,
};

fn load<T: for<'de> Deserialize<'de>>(name: &str) -> T {
    let path = ubume_testkit::golden_dir("text").join(name);
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    serde_json::from_str(&text).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

/// Collects mismatches so one run reports the whole picture, then fails with a sample.
#[derive(Default)]
struct Report {
    checked: usize,
    failures: Vec<String>,
}

impl Report {
    fn check<T: PartialEq + std::fmt::Debug>(
        &mut self,
        what: impl FnOnce() -> String,
        got: T,
        want: T,
    ) {
        self.checked += 1;
        if got != want && self.failures.len() < 400 {
            self.failures
                .push(format!("{}\n   got: {got:?}\n  want: {want:?}", what()));
        }
    }

    fn finish(self, name: &str) {
        assert!(
            self.failures.is_empty(),
            "{name}: {} of {} checks differ from the reference (showing up to 25)\n{}",
            self.failures.len(),
            self.checked,
            self.failures
                .iter()
                .take(25)
                .cloned()
                .collect::<Vec<_>>()
                .join("\n")
        );
        assert!(self.checked > 0, "{name}: no checks ran");
        println!("{name}: {} checks match the reference", self.checked);
    }
}

#[derive(Deserialize)]
struct ScalarWidths {
    runs: Vec<(u32, u32, usize, usize)>,
}

#[test]
fn every_scalar_has_the_reference_width() {
    let golden: ScalarWidths = load("scalar_width.json");
    let mut report = Report::default();
    let mut covered = 0u32;
    for (start, end, want_string_width, want_width) in golden.runs {
        for cp in start..=end {
            let Some(scalar) = char::from_u32(cp) else {
                continue;
            };
            covered += 1;
            let text = scalar.to_string();
            report.check(
                || format!("stringWidth U+{cp:04X}"),
                string_width(&text),
                want_string_width,
            );
            report.check(
                || format!("getTextWidth U+{cp:04X}"),
                width(&text),
                want_width,
            );
        }
    }
    assert_eq!(covered, 0x110000 - 0x800, "every scalar value is covered");
    report.finish("scalar widths");
}

#[derive(Deserialize)]
struct UnitsCase {
    text: String,
    width: usize,
    #[serde(rename = "stringWidth")]
    string_width: usize,
    stripped: String,
    units: Vec<(String, usize, usize, usize)>,
}

#[test]
fn units_and_widths_match_the_reference() {
    let cases: Vec<UnitsCase> = load("units.json");
    let mut report = Report::default();
    for case in &cases {
        let text = &case.text;
        report.check(|| format!("getTextWidth {text:?}"), width(text), case.width);
        report.check(
            || format!("stringWidth {text:?}"),
            string_width(text),
            case.string_width,
        );
        report.check(
            || format!("stripAnsi {text:?}"),
            ubume_text::ansi::strip(text).into_owned(),
            case.stripped.clone(),
        );
        let got: Vec<(String, usize, usize, usize)> = units(text)
            .into_iter()
            .map(|unit| (unit.text.to_string(), unit.start, unit.end, unit.width))
            .collect();
        report.check(|| format!("getTextUnits {text:?}"), got, case.units.clone());
        for unit in units(text) {
            assert_eq!(
                &text[unit.bytes.clone()],
                unit.text,
                "byte range addresses the unit"
            );
        }
    }
    report.finish("units");
}

#[derive(Deserialize)]
struct WrapRows {
    width: usize,
    first: Option<usize>,
    rows: Vec<(String, usize, usize, u8)>,
}

#[derive(Deserialize)]
struct WrapCase {
    text: String,
    rows: Vec<WrapRows>,
    command: Vec<(usize, Vec<String>)>,
    clamp: Vec<(usize, String)>,
    split: Vec<(usize, String, String, String)>,
}

#[test]
fn wrapping_and_truncation_match_the_reference() {
    let cases: Vec<WrapCase> = load("wrap.json");
    let mut report = Report::default();
    for case in &cases {
        let text = &case.text;
        for variant in &case.rows {
            let got: Vec<(String, usize, usize, u8)> =
                wrap_rows(text, variant.width, variant.first)
                    .into_iter()
                    .map(|row| {
                        let code = match row.break_type {
                            BreakType::Soft => 0,
                            BreakType::Hard => 1,
                            BreakType::End => 2,
                        };
                        (row.text, row.start, row.end, code)
                    })
                    .collect();
            report.check(
                || {
                    format!(
                        "wrapTextRows {text:?} width {} first {:?}",
                        variant.width, variant.first
                    )
                },
                got,
                variant.rows.clone(),
            );
        }
        for (max, want) in &case.command {
            report.check(
                || format!("wrapCommandText {text:?} width {max}"),
                wrap_command(text, *max),
                want.clone(),
            );
        }
        for (max, want) in &case.clamp {
            report.check(
                || format!("clampVisualText {text:?} width {max}"),
                clamp_visual(text, *max),
                want.clone(),
            );
        }
        for (column, before, current, after) in &case.split {
            let got = split_at_column(text, *column);
            report.check(
                || format!("splitTextAtColumn {text:?} column {column}"),
                (
                    got.before.to_string(),
                    got.current.to_string(),
                    got.after.to_string(),
                ),
                (before.clone(), current.clone(), after.clone()),
            );
        }
    }
    report.finish("wrapping");
}

#[derive(Deserialize)]
struct NormalizeCase {
    text: String,
    #[serde(rename = "lineBreaks")]
    line_breaks: String,
    #[serde(rename = "stripIds")]
    strip_ids: String,
    titles: Vec<(usize, String)>,
    clamps: Vec<(usize, String)>,
}

#[test]
fn normalization_matches_the_reference() {
    let cases: Vec<NormalizeCase> = load("normalize.json");
    let mut report = Report::default();
    for case in &cases {
        let text = &case.text;
        report.check(
            || format!("normalizeLineBreaks {text:?}"),
            normalize_line_breaks(text).into_owned(),
            case.line_breaks.clone(),
        );
        report.check(
            || format!("stripAttachmentIds {text:?}"),
            strip_attachment_ids(text).into_owned(),
            case.strip_ids.clone(),
        );
        for (max, want) in &case.titles {
            report.check(
                || format!("titleFromText {text:?} max {max}"),
                title_from_text(text, *max),
                want.clone(),
            );
        }
        for (max, want) in &case.clamps {
            report.check(
                || format!("clampText {text:?} max {max}"),
                clamp_text(text, *max),
                want.clone(),
            );
        }
    }
    report.finish("normalization");
}

#[derive(Deserialize)]
struct NumberCase {
    bits: String,
    string: String,
    fixed: Vec<String>,
    round: String,
    #[serde(rename = "roundIsNegativeZero")]
    round_is_negative_zero: bool,
    #[serde(rename = "enUs")]
    en_us: String,
    duration: String,
}

#[test]
fn number_formatting_matches_javascript() {
    let cases: Vec<NumberCase> = load("numbers.json");
    let mut report = Report::default();
    for case in &cases {
        let value = f64::from_bits(case.bits.parse().expect("bits are a u64"));
        report.check(
            || format!("String({value:e})"),
            js::number_to_string(value),
            case.string.clone(),
        );
        for (digits, want) in case.fixed.iter().enumerate() {
            report.check(
                || format!("({value:e}).toFixed({digits})"),
                js::to_fixed(value, digits),
                want.clone(),
            );
        }
        let rounded = js::round(value);
        report.check(
            || format!("Math.round({value:e})"),
            js::number_to_string(rounded),
            case.round.clone(),
        );
        report.check(
            || format!("Math.round({value:e}) sign of zero"),
            rounded == 0.0 && rounded.is_sign_negative(),
            case.round_is_negative_zero,
        );
        report.check(
            || format!("({value:e}).toLocaleString(\"en-US\")"),
            js::to_locale_string_en_us(value),
            case.en_us.clone(),
        );
        report.check(
            || format!("formatDuration({value:e})"),
            format_duration(value),
            case.duration.clone(),
        );
    }
    report.finish("numbers");
}

#[derive(Deserialize)]
struct AnsiCase {
    text: String,
    widest: usize,
    wraps: Vec<(usize, Vec<String>)>,
    slices: Vec<(usize, Option<usize>, String)>,
    truncates: Vec<(usize, String, String, String)>,
}

#[derive(Deserialize)]
struct AnsiGolden {
    /// `[trim, hard, wordWrap]` per wrap mode, in the order results are listed.
    modes: Vec<(bool, bool, bool)>,
    cases: Vec<AnsiCase>,
}

#[test]
fn ansi_wrap_slice_and_truncate_match_the_libraries() {
    use ubume_text::ansi::{TruncatePosition, WrapOptions, slice, truncate, widest_line, wrap};

    let golden: AnsiGolden = load("ansi.json");
    assert_eq!(
        golden.modes[0],
        (false, true, true),
        "the first mode is Ink's wrap"
    );
    assert_eq!(
        golden.modes[1],
        (false, true, false),
        "the second mode is Ink's hard wrap"
    );
    let mut report = Report::default();
    for case in &golden.cases {
        let text = &case.text;
        report.check(
            || format!("widestLine {text:?}"),
            widest_line(text),
            case.widest,
        );
        for (columns, results) in &case.wraps {
            for (want, (trim, hard, word_wrap)) in results.iter().zip(&golden.modes) {
                let options = WrapOptions {
                    trim: *trim,
                    hard: *hard,
                    word_wrap: *word_wrap,
                };
                report.check(
                    || format!("wrapAnsi {text:?} columns {columns} {options:?}"),
                    wrap(text, *columns, options),
                    want.clone(),
                );
            }
        }
        for (start, end, want) in &case.slices {
            report.check(
                || format!("sliceAnsi {text:?} {start}..{end:?}"),
                slice(text, *start, *end),
                want.clone(),
            );
        }
        for (columns, start, middle, end) in &case.truncates {
            for (position, want) in [
                (TruncatePosition::Start, start),
                (TruncatePosition::Middle, middle),
                (TruncatePosition::End, end),
            ] {
                report.check(
                    || format!("cliTruncate {text:?} columns {columns} {position:?}"),
                    truncate(text, *columns, position),
                    want.clone(),
                );
            }
        }
    }
    report.finish("ansi");
}

#[test]
fn locale_compare_matches_javascript() {
    let pairs: Vec<(String, String, i8)> = load("collate.json");
    let mut report = Report::default();
    for (left, right, want) in &pairs {
        let got = match js::locale_compare(left, right) {
            std::cmp::Ordering::Less => -1,
            std::cmp::Ordering::Equal => 0,
            std::cmp::Ordering::Greater => 1,
        };
        report.check(|| format!("{left:?}.localeCompare({right:?})"), got, *want);
    }
    report.finish("collation");
}
