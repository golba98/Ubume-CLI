//! Replays the developer-mark and animation goldens dumped from the reference by
//! `parity/ui/logo_animation.ts`.

use serde_json::{Value, json};
use ubume_core::config::settings::StartupLogoStyle;
use ubume_core::env::{Env, Platform};
use ubume_core::shared::startup_logo_dimensions::LogoCellSize;
use ubume_testkit::{Report, load_golden};
use ubume_ui::render::startup_animation::{
    NO_STARTUP_ANIMATION_ENV, STARTUP_ANIMATION_DURATION, STARTUP_LOGO_FRAMES,
    StartupAnimationDecision, StartupLogoGrid, build_startup_logo_grid, final_startup_logo_frame,
    should_play_startup_animation, startup_logo_grid, startup_logo_pose, startup_logo_row_text,
};
use ubume_ui::render::startup_logo_asset::{
    LogoColors, LogoPart, LogoPose, is_svg_logo_color, logo_half_cell, startup_logo_svg,
};
use ubume_ui::render::use_startup_logo_animation::StartupLogoAnimation;
use ubume_ui::rows::Tone;

fn golden() -> Value {
    load_golden("ui", "logo_animation.json")
}

fn opt(value: &Value) -> Option<f64> {
    value.as_f64()
}

fn cell_size(value: &Value) -> LogoCellSize {
    LogoCellSize {
        columns: value["columns"].as_u64().unwrap_or(0) as u32,
        rows: value["rows"].as_u64().unwrap_or(0) as u32,
    }
}

fn encode(grid: &StartupLogoGrid) -> Value {
    let rows: Vec<Value> = grid
        .rows
        .iter()
        .map(|row| {
            let glyphs: String = row
                .iter()
                .map(|cell| cell.map_or(' ', |cell| cell.char))
                .collect();
            let tones: String = row
                .iter()
                .map(|cell| match cell.map(|cell| cell.tone) {
                    Some(Tone::LogoPrimary) => 'p',
                    Some(Tone::LogoSecondary) => 's',
                    Some(Tone::Text) => 't',
                    Some(_) => '?',
                    None => '.',
                })
                .collect();
            json!([glyphs, tones])
        })
        .collect();
    json!({ "width": grid.width, "height": grid.height, "rows": rows })
}

fn colors(value: &Value) -> LogoColors {
    let text = |key: &str| value[key].as_str().unwrap_or("").to_string();
    LogoColors {
        primary: text("primary"),
        secondary: text("secondary"),
        highlight: text("highlight"),
    }
}

#[test]
fn frames_and_poses_match_the_reference() {
    let golden = golden();
    let mut report = Report::default();
    let frames = golden["frames"].as_array().expect("frames");
    report.check(
        || "frame count".into(),
        STARTUP_LOGO_FRAMES.len(),
        frames.len(),
    );
    for (frame, want) in STARTUP_LOGO_FRAMES.iter().zip(frames) {
        report.check(
            || format!("frame {}", frame.index),
            (
                frame.index as u64,
                frame.at_ms,
                frame.pose.left,
                frame.pose.right,
                frame.impact,
            ),
            (
                want["index"].as_u64().unwrap_or(99),
                want["atMs"].as_f64().unwrap_or(f64::NAN),
                opt(&want["pose"]["left"]),
                opt(&want["pose"]["right"]),
                want["impact"].as_bool().unwrap_or(false),
            ),
        );
    }
    for case in golden["poses"].as_array().expect("poses") {
        let at_ms = case[0].as_f64().unwrap_or(f64::NAN);
        let pose = startup_logo_pose(at_ms);
        report.check(
            || format!("pose {at_ms}"),
            (pose.left, pose.right),
            (opt(&case[1]), opt(&case[2])),
        );
    }
    let constants = &golden["constants"];
    report.check(
        || "constants".into(),
        (STARTUP_ANIMATION_DURATION, NO_STARTUP_ANIMATION_ENV),
        (
            constants["duration"].as_f64().unwrap_or(0.0),
            constants["noAnimationEnv"].as_str().unwrap_or(""),
        ),
    );
    report.finish("animation frames and poses");
}

#[test]
fn every_frame_equals_the_reference_baseline_fixture() {
    let golden = golden();
    let mut report = Report::default();
    let baseline = golden["baseline"].as_array().expect("baseline");
    report.check(|| "baseline frames".into(), baseline.len(), 14);
    for (frame, want) in STARTUP_LOGO_FRAMES.iter().zip(baseline) {
        let grid: StartupLogoGrid = serde_json::from_value(want["grid"].clone()).expect("grid");
        report.check(
            || format!("baseline {}", frame.at_ms),
            (
                frame.at_ms,
                frame.impact,
                startup_logo_grid(
                    frame,
                    LogoCellSize {
                        columns: 12,
                        rows: 3,
                    },
                ),
            ),
            (
                want["atMs"].as_f64().unwrap_or(f64::NAN),
                want["impact"].as_bool().unwrap_or(false),
                grid,
            ),
        );
    }
    report.finish("animation baseline");
}

#[test]
fn grids_match_the_reference() {
    let golden = golden();
    let mut report = Report::default();
    for case in golden["grids"].as_array().expect("grids") {
        let size = cell_size(&case["size"]);
        let frame = &STARTUP_LOGO_FRAMES[case["frame"].as_u64().unwrap_or(0) as usize];
        report.check(
            || format!("grid {size:?} frame {}", frame.index),
            encode(&startup_logo_grid(frame, size)),
            case["grid"].clone(),
        );
    }
    for case in golden["offsetGrids"].as_array().expect("offsetGrids") {
        let size = cell_size(&case["size"]);
        let grid = build_startup_logo_grid(opt(&case["left"]), opt(&case["right"]), size);
        report.check(
            || format!("offsets {} {} {size:?}", case["left"], case["right"]),
            encode(&grid),
            case["grid"].clone(),
        );
    }
    let sample = startup_logo_grid(
        final_startup_logo_frame(),
        LogoCellSize {
            columns: 24,
            rows: 6,
        },
    );
    for case in golden["rowTexts"].as_array().expect("rowTexts") {
        let row = case[0].as_i64().unwrap_or(0);
        let text = usize::try_from(row)
            .map_or_else(|_| String::new(), |row| startup_logo_row_text(&sample, row));
        report.check(
            || format!("row text {row}"),
            text.as_str(),
            case[1].as_str().unwrap_or(""),
        );
    }
    report.finish("logo grids");
}

#[test]
fn half_cells_svgs_and_colors_match_the_reference() {
    let golden = golden();
    let mut report = Report::default();
    for case in golden["halfCells"].as_array().expect("halfCells") {
        let part = match case[0].as_str().unwrap_or("") {
            "left" => LogoPart::Left,
            "right" => LogoPart::Right,
            _ => LogoPart::Slash,
        };
        let size = LogoCellSize {
            columns: case[4].as_u64().unwrap_or(0) as u32,
            rows: case[5].as_u64().unwrap_or(0) as u32,
        };
        let got = logo_half_cell(
            part,
            case[1].as_f64().unwrap_or(f64::NAN),
            case[2].as_f64().unwrap_or(f64::NAN),
            case[3].as_f64().unwrap_or(f64::NAN),
            size,
        );
        report.check(
            || format!("half cell {case}"),
            got,
            case[6].as_bool().unwrap_or(false),
        );
    }
    for case in golden["svgs"].as_array().expect("svgs") {
        let pose = match case.get("frame").and_then(Value::as_u64) {
            Some(index) => STARTUP_LOGO_FRAMES[index as usize].pose,
            None => LogoPose {
                left: opt(&case["pose"]["left"]),
                right: opt(&case["pose"]["right"]),
            },
        };
        let impact = case["impact"].as_bool().unwrap_or(false);
        report.check(
            || format!("svg {case}"),
            startup_logo_svg(pose, &colors(&case["colors"]), impact),
            case["svg"].as_str().unwrap_or("").to_string(),
        );
    }
    for case in golden["colorChecks"].as_array().expect("colorChecks") {
        let color = case[0].as_str().unwrap_or("");
        report.check(
            || format!("color {color:?}"),
            is_svg_logo_color(color),
            case[1].as_bool().unwrap_or(false),
        );
    }
    report.finish("half cells and svg");
}

#[test]
fn animation_gate_matches_the_reference() {
    let golden = golden();
    let mut report = Report::default();
    for case in golden["gates"].as_array().expect("gates") {
        let pairs: Vec<(String, String)> = case["env"]
            .as_object()
            .expect("env")
            .iter()
            .map(|(key, value)| (key.clone(), value.as_str().unwrap_or("").to_string()))
            .collect();
        let env = Env::from_pairs(Platform::Linux, pairs);
        let logo_size = (!case["logoSize"].is_null()).then(|| cell_size(&case["logoSize"]));
        let decision = StartupAnimationDecision {
            is_tty: case["isTTY"].as_bool().unwrap_or(false),
            env: &env,
            logo_style: StartupLogoStyle::from_id(case["logoStyle"].as_str().unwrap_or(""))
                .expect("style"),
            animation_enabled: case["animationEnabled"].as_bool().unwrap_or(false),
            logo_size,
        };
        report.check(
            || format!("gate {case}"),
            should_play_startup_animation(&decision),
            case["play"].as_bool().unwrap_or(false),
        );
    }
    report.finish("animation gate");
}

/// The reference's fake clock around the animation: timers fire at their deadline on the
/// internal time line, while the animation reads that time plus a skew.
struct Harness {
    animation: StartupLogoAnimation,
    internal: f64,
    skew: f64,
    pending: Option<(f64, f64)>,
}

impl Harness {
    fn now(&self) -> f64 {
        self.internal + self.skew
    }

    fn adopt_timer(&mut self) {
        self.pending = self
            .animation
            .timer()
            .map(|timer| (self.internal + timer.delay, timer.delay));
    }

    fn observe(&self) -> Value {
        let frame = self.animation.frame();
        let pending: Vec<Value> = self
            .pending
            .iter()
            .map(|(at, ms)| json!([at, ms]))
            .collect();
        json!({
            "frame": frame.index,
            "final": std::ptr::eq(frame, final_startup_logo_frame()),
            "pending": pending,
        })
    }
}

fn normalize(value: &Value) -> Value {
    // Numbers compare as doubles.
    match value {
        Value::Number(number) => json!(number.as_f64()),
        Value::Array(items) => Value::Array(items.iter().map(normalize).collect()),
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(key, value)| (key.clone(), normalize(value)))
                .collect(),
        ),
        other => other.clone(),
    }
}

#[test]
fn the_animation_state_follows_the_rendered_reference_hook() {
    let golden = golden();
    let mut report = Report::default();
    for (index, scenario) in golden["hook"].as_array().expect("hook").iter().enumerate() {
        let initial = scenario["initial"].as_bool().unwrap_or(false);
        let mut harness = Harness {
            animation: StartupLogoAnimation::new(initial, 0.0),
            internal: 0.0,
            skew: 0.0,
            pending: None,
        };
        harness.adopt_timer();
        for (step_index, step) in scenario["steps"]
            .as_array()
            .expect("steps")
            .iter()
            .enumerate()
        {
            match step["op"].as_str().unwrap_or("") {
                "mount" => {}
                "advance" => {
                    let target = harness.internal + step["ms"].as_f64().unwrap_or(0.0);
                    while let Some((at, _)) = harness.pending
                        && at <= target
                    {
                        harness.internal = at;
                        harness.pending = None;
                        let now = harness.now();
                        harness.animation.fire(now);
                        harness.adopt_timer();
                    }
                    harness.internal = target;
                }
                "rerender" => {
                    let before = harness.animation.timer();
                    let now = harness.now();
                    harness
                        .animation
                        .set_enabled(step["enabled"].as_bool().unwrap_or(false), now);
                    if harness.animation.timer() != before {
                        harness.adopt_timer();
                    }
                }
                "skew" => harness.skew += step["by"].as_f64().unwrap_or(0.0),
                "unmount" => {
                    harness.animation.unmount();
                    harness.pending = None;
                }
                other => panic!("unknown op {other}"),
            }
            let want = json!({
                "frame": step["frame"],
                "final": step["final"],
                "pending": step["pending"],
            });
            report.check(
                || format!("scenario {index} step {step_index} {step}"),
                normalize(&harness.observe()),
                normalize(&want),
            );
        }
    }
    report.finish("animation hook");
}
