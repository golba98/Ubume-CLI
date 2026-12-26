//! Replays `golden/term/color.json`, dumped from the reference by `parity/term/color.ts`.

use std::collections::BTreeMap;

use serde::Deserialize;
use ubume_term::color::{
    ColorDepth, chalk_level, encode_line, measured_color_depth, stream_color_bits,
};
use ubume_term::{Color, Line, Run, Style};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Case {
    env: BTreeMap<String, String>,
    #[serde(rename = "isTTY")]
    is_tty: bool,
    argv: Vec<String>,
    stream: u8,
    measured: u8,
    measured_fallback: u8,
    chalk: u8,
}

#[derive(Deserialize)]
struct Encoding {
    color: String,
    fg: [String; 3],
    bg: [String; 3],
}

#[derive(Deserialize)]
struct Golden {
    platform: String,
    cases: Vec<Case>,
    encodings: Vec<Encoding>,
}

fn load() -> Golden {
    let path = ubume_testkit::golden_dir("term").join("color.json");
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    serde_json::from_str(&text).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

fn bits(depth: ColorDepth) -> u8 {
    match depth {
        ColorDepth::None => 0,
        ColorDepth::Ansi16 => 4,
        ColorDepth::Ansi256 => 8,
        ColorDepth::TrueColor => 24,
    }
}

fn fail_if_any(name: &str, checked: usize, failures: &[String]) {
    assert!(
        failures.is_empty(),
        "{name}: {} of {checked} checks differ from the reference (showing up to 30)\n{}",
        failures.len(),
        failures
            .iter()
            .take(30)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
    );
    println!("{name}: {checked} checks match the reference");
}

#[test]
fn color_depth_detection_matches_the_reference() {
    let golden = load();
    assert_ne!(
        golden.platform, "win32",
        "the golden was recorded on a non-Windows platform"
    );
    let mut failures = Vec::new();
    let mut checked = 0;
    let mut check = |what: &str, case: &Case, got: u8, want: u8| {
        checked += 1;
        if got != want {
            failures.push(format!(
                "{what} {:?} tty={} argv={:?}: got {got}, want {want}",
                case.env, case.is_tty, case.argv
            ));
        }
    };
    for case in &golden.cases {
        let stream = stream_color_bits(&case.env, false);
        check("getColorDepth", case, stream, case.stream);
        check(
            "measuredColorDepth",
            case,
            bits(measured_color_depth(
                &case.env,
                case.is_tty,
                Some(case.stream),
            )),
            case.measured,
        );
        check(
            "measuredColorDepth without a stream depth",
            case,
            bits(measured_color_depth(&case.env, case.is_tty, None)),
            case.measured_fallback,
        );
        check(
            "chalk level",
            case,
            chalk_level(&case.env, &case.argv, case.is_tty, false),
            case.chalk,
        );
    }
    fail_if_any("color depth", checked, &failures);
}

/// The variables, whether there is a terminal, the arguments, then chalk's level and the bits
/// of the stream.
type OnWindows = (
    &'static [(&'static str, &'static str)],
    bool,
    &'static [&'static str],
    u8,
    u8,
);

/// The golden cannot hold these: the reference asks the system it runs on for its version.
#[test]
fn windows_has_every_color_although_its_terminals_set_no_variable() {
    let cases: [OnWindows; 10] = [
        (&[], true, &[], 3, 24),
        (&[("WT_SESSION", "1")], true, &[], 3, 24),
        (&[("TERM", "xterm")], true, &[], 3, 24),
        (&[("CI", "1")], true, &[], 3, 24),
        (&[("TERM", "dumb")], true, &[], 0, 1),
        (&[("NO_COLOR", "1")], true, &[], 3, 1),
        (&[("FORCE_COLOR", "0")], true, &[], 0, 1),
        (&[("FORCE_COLOR", "1")], true, &[], 3, 4),
        (&[], true, &["--no-color"], 0, 24),
        (&[], false, &[], 0, 24),
    ];
    for (variables, is_tty, arguments, level, bits) in cases {
        let env: BTreeMap<String, String> = variables
            .iter()
            .map(|(name, value)| ((*name).to_string(), (*value).to_string()))
            .collect();
        let argv: Vec<String> = arguments.iter().map(|text| (*text).to_string()).collect();
        let case = format!("{variables:?} tty={is_tty} argv={arguments:?}");
        assert_eq!(chalk_level(&env, &argv, is_tty, true), level, "{case}");
        assert_eq!(stream_color_bits(&env, true), bits, "{case}");
    }
    let none = BTreeMap::new();
    assert_eq!(chalk_level(&none, &[], true, false), 0, "elsewhere");
    assert_eq!(stream_color_bits(&none, false), 1, "elsewhere");
}

#[test]
fn colors_encode_as_in_the_reference_at_every_depth() {
    let golden = load();
    let depths = [
        ColorDepth::TrueColor,
        ColorDepth::Ansi256,
        ColorDepth::Ansi16,
    ];
    let mut failures = Vec::new();
    let mut checked = 0;
    for encoding in &golden.encodings {
        let color = Color::hex(&encoding.color).expect("the golden holds #rrggbb colors");
        let fg = Line {
            runs: vec![Run {
                text: "x".into(),
                style: Style::fg(color),
            }],
        };
        let bg_style = Style {
            bg: Some(color),
            bold: true,
            italic: true,
            underline: true,
            strikethrough: true,
            ..Style::PLAIN
        };
        let bg = Line {
            runs: vec![Run {
                text: "x".into(),
                style: bg_style,
            }],
        };
        for (index, depth) in depths.iter().enumerate() {
            for (line, want) in [(&fg, &encoding.fg[index]), (&bg, &encoding.bg[index])] {
                checked += 1;
                let mut got = String::new();
                encode_line(line, *depth, &mut got);
                if got != *want {
                    failures.push(format!(
                        "{} at {depth:?}: got {got:?}, want {want:?}",
                        encoding.color
                    ));
                }
            }
        }
    }
    fail_if_any("color encoding", checked, &failures);
}

#[test]
fn no_color_depth_writes_bare_text() {
    let line = Line {
        runs: vec![Run {
            text: "plain".into(),
            style: Style::fg(Color::RED),
        }],
    };
    let mut out = String::new();
    encode_line(&line, ColorDepth::None, &mut out);
    assert_eq!(out, "plain");
}
