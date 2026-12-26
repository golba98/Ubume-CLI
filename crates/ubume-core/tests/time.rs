//! Replays the date and time goldens dumped from the reference by `parity/core/time.ts`.

use serde::Deserialize;
use ubume_core::time::{
    Zone, format_clock_24, format_iso_date, format_month_day, format_time, format_time_short,
    format_weekday_short, parse_iso, to_iso_string,
};
use ubume_json::Value;
use ubume_testkit::{Report, load_golden};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FormatCase {
    ms: f64,
    offset_seconds: i32,
    time: String,
    time_short: String,
    month_day: String,
    clock24: String,
    weekday: String,
    iso_date: String,
}

#[derive(Deserialize)]
struct IsoCase {
    ms: Value,
    text: Option<String>,
}

#[derive(Deserialize)]
struct ParseCase {
    text: String,
    ms: Option<f64>,
}

#[derive(Deserialize)]
struct Golden {
    formats: Vec<FormatCase>,
    iso: Vec<IsoCase>,
    parse: Vec<ParseCase>,
}

#[test]
fn dates_and_times_match_the_reference() {
    // Spellings outside ISO 8601 that the reference's engine reads with its free-form parser,
    // as local time. They are not dates here (DIVERGENCES.md).
    const FREE_FORM: [&str; 3] = [" 2026-12-08", "2026-12-08 ", "2026-1-8"];

    let golden: Golden = load_golden("core", "time.json");
    let mut report = Report::default();
    for case in &golden.formats {
        let zone = Zone::Fixed {
            offset_seconds: case.offset_seconds,
        };
        let what =
            |name: &str| format!("{name} of {} at {:+} seconds", case.ms, case.offset_seconds);
        report.check(
            || what("time"),
            format_time(case.ms, zone),
            case.time.clone(),
        );
        report.check(
            || what("short time"),
            format_time_short(case.ms, zone),
            case.time_short.clone(),
        );
        report.check(
            || what("month and day"),
            format_month_day(case.ms, zone),
            case.month_day.clone(),
        );
        report.check(
            || what("24-hour clock"),
            format_clock_24(case.ms, zone),
            case.clock24.clone(),
        );
        report.check(
            || what("weekday"),
            format_weekday_short(case.ms, zone),
            case.weekday.clone(),
        );
        report.check(
            || what("date"),
            format_iso_date(case.ms, zone),
            case.iso_date.clone(),
        );
    }
    for case in &golden.iso {
        let ms = match &case.ms {
            Value::String(text) => match text.as_str() {
                "NaN" => f64::NAN,
                "Infinity" => f64::INFINITY,
                other => panic!("unexpected time {other}"),
            },
            value => value.as_f64().expect("a number"),
        };
        report.check(
            || format!("ISO string of {ms}"),
            to_iso_string(ms),
            case.text.clone(),
        );
    }
    let mut free_form = 0;
    for case in &golden.parse {
        if FREE_FORM.contains(&case.text.as_str()) {
            free_form += 1;
            assert!(
                case.ms.is_some(),
                "{:?} is a date to the reference",
                case.text
            );
            report.check(
                || format!("{:?} is not read", case.text),
                parse_iso(&case.text, Zone::UTC),
                None,
            );
            continue;
        }
        report.check(
            || format!("parse {:?}", case.text),
            parse_iso(&case.text, Zone::UTC),
            case.ms,
        );
    }
    assert_eq!(
        free_form,
        FREE_FORM.len(),
        "every listed spelling is in the corpus"
    );
    assert!(golden.formats.len() > 3000 && golden.parse.len() > 400);
    report.finish("dates and times");
}
