//! Replays the theme goldens dumped from the reference by `parity/ui/rows.ts`.

use std::collections::BTreeMap;

use serde::Deserialize;
use ubume_json::{Object, Value};
use ubume_term::color::sgr_color;
use ubume_term::{Color, ColorDepth};
use ubume_testkit::{Report, load_golden};
use ubume_ui::rows::Tone;
use ubume_ui::theme::{Theme, ThemeToken};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct InkCase {
    color: String,
    chalk_property: bool,
    fg: Vec<Option<String>>,
    bg: Vec<Option<String>>,
}

#[derive(Deserialize)]
struct CustomCase {
    name: String,
    custom: Option<Object>,
    resolved: Object,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Golden {
    themes: BTreeMap<String, BTreeMap<String, String>>,
    tone_keys: BTreeMap<String, String>,
    ink: Vec<InkCase>,
    custom_themes: Vec<CustomCase>,
}

/// Color strings the reference handles in ways this port deliberately does not follow: chalk
/// style names used as colors, and color components above 255 (DIVERGENCES.md).
const NOT_FOLLOWED: [&str; 14] = [
    "bold",
    "dim",
    "italic",
    "underline",
    "inverse",
    "hidden",
    "strikethrough",
    "visible",
    "reset",
    "bgRed",
    "bgBlue",
    "ansi256(256)",
    "rgb(256,0,0)",
    "rgb(0,0,300)",
];

#[test]
fn palettes_and_the_tone_map_match_the_reference() {
    let golden: Golden = load_golden("ui", "theme.json");
    let mut report = Report::default();

    let names: Vec<&str> = Theme::built_in_names().collect();
    report.check(
        || "built-in theme names".into(),
        names.len(),
        golden.themes.len(),
    );
    for (name, values) in &golden.themes {
        let Some(theme) = Theme::built_in(name) else {
            report.check(|| format!("theme {name} exists"), false, true);
            continue;
        };
        report.check(
            || format!("{name}: token count"),
            ThemeToken::ALL.len(),
            values.len(),
        );
        for token in ThemeToken::ALL {
            let want = values.get(token.key()).map(String::as_str);
            report.check(|| format!("{name}.{}", token.key()), theme.raw(token), want);
            report.check(
                || format!("{name}.{} as a row color", token.key()),
                theme.measured(token),
                want.and_then(Color::hex),
            );
        }
    }

    report.check(
        || "tone count".into(),
        Tone::ALL.len(),
        golden.tone_keys.len(),
    );
    for tone in Tone::ALL {
        let name = serde_json::to_value(tone).expect("a tone serializes");
        let name = name.as_str().expect("a tone is a string");
        report.check(
            || format!("tone {name}"),
            Some(tone.theme_token().key()),
            golden.tone_keys.get(name).map(String::as_str),
        );
    }

    for case in &golden.custom_themes {
        let theme = Theme::resolve(&case.name, case.custom.as_ref());
        for token in ThemeToken::ALL {
            let want = match case.resolved.get(token.key()) {
                Some(Value::String(text)) => Some(text.as_str()),
                _ => None,
            };
            report.check(
                || format!("{} with {:?}: {}", case.name, case.custom, token.key()),
                theme.raw(token),
                want,
            );
        }
    }

    report.finish("themes");
}

#[test]
fn color_strings_are_read_as_ink_reads_them() {
    let golden: Golden = load_golden("ui", "theme.json");
    let mut report = Report::default();
    let depths = [
        ColorDepth::Ansi16,
        ColorDepth::Ansi256,
        ColorDepth::TrueColor,
    ];
    let mut not_followed = 0;
    for case in &golden.ink {
        let color = Color::ink(&case.color);
        if NOT_FOLLOWED.contains(&case.color.as_str()) {
            not_followed += 1;
            report.check(
                || format!("{:?} is not a color here", case.color),
                color,
                None,
            );
            continue;
        }
        assert!(
            !case.chalk_property || color.is_some(),
            "{:?} is a chalk property the port neither reads nor lists as not followed",
            case.color
        );
        for (index, depth) in depths.into_iter().enumerate() {
            for (background, want) in [(false, &case.fg[index]), (true, &case.bg[index])] {
                report.check(
                    || format!("{:?} at {depth:?}, background {background}", case.color),
                    color.and_then(|color| sgr_color(color, background, depth)),
                    want.clone(),
                );
            }
        }
    }
    assert_eq!(
        not_followed,
        NOT_FOLLOWED.len(),
        "every listed string is in the corpus"
    );
    report.finish("ink colors");
}
