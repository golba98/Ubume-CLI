//! Replays goldens dumped from the reference runtime by `parity/json/dump.ts`.

use serde::Deserialize;
use ubume_json::{parse, parse_toml, stringify, stringify_pretty};

fn load<T: for<'de> Deserialize<'de>>(name: &str) -> T {
    let path = ubume_testkit::golden_dir("json").join(name);
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    serde_json::from_str(&text).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

fn assert_no_failures(name: &str, checked: usize, failures: &[String]) {
    assert!(checked > 0, "{name}: no checks ran");
    assert!(
        failures.is_empty(),
        "{name}: {} of {checked} cases differ from the reference (showing up to 25)\n{}",
        failures.len(),
        failures
            .iter()
            .take(25)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
    );
    println!("{name}: {checked} cases match the reference");
}

#[derive(Deserialize)]
struct RoundTrip {
    source: String,
    compact: Option<String>,
    pretty: Option<String>,
}

#[derive(Deserialize)]
struct RoundTrips {
    cases: Vec<RoundTrip>,
}

#[test]
fn parse_then_stringify_matches_javascript() {
    let golden: RoundTrips = load("roundtrip.json");
    let mut failures = Vec::new();
    for case in &golden.cases {
        let got = parse(&case.source).ok();
        let compact = got.as_ref().map(stringify);
        let pretty = got.as_ref().map(stringify_pretty);
        if compact != case.compact {
            failures.push(format!(
                "{:?}\n   got: {compact:?}\n  want: {:?}",
                case.source, case.compact
            ));
        } else if pretty != case.pretty {
            failures.push(format!(
                "pretty {:?}\n   got: {pretty:?}\n  want: {:?}",
                case.source, case.pretty
            ));
        }
    }
    assert_no_failures("JSON round trip", golden.cases.len(), &failures);
}

#[derive(Deserialize)]
struct TomlCase {
    source: String,
    json: Option<String>,
}

#[derive(Deserialize)]
struct TomlCases {
    cases: Vec<TomlCase>,
}

#[test]
fn toml_parses_as_in_the_reference_runtime() {
    let golden: TomlCases = load("toml.json");
    let mut failures = Vec::new();
    for case in &golden.cases {
        let parsed = parse_toml(&case.source);
        let got = parsed.as_ref().ok().map(stringify);
        if got != case.json {
            failures.push(format!(
                "{:?}\n   got: {got:?} {}\n  want: {:?}",
                case.source,
                parsed.err().unwrap_or_default(),
                case.json
            ));
        }
    }
    assert_no_failures("TOML", golden.cases.len(), &failures);
}
