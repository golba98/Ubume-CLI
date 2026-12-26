//! Replays `golden/ui/transcript_app_shell_scenes.json`: the application's own composition of
//! the screen, as `App.tsx` mounts it, drawn by the reference's Ink in its test terminal. The
//! main screen is the transcript shell around the real bottom composer; every other screen is
//! the overlay shell around a stand-in panel and the same composer, with the transcript held
//! hidden behind it. After each step the rows written into scrollback and the live rows are
//! compared with what Ink wrote, cell for cell.

mod panel_support;
mod shell_support;

use panel_support::check_frame;
use serde_json::Value;
use shell_support::transcript_support::{Player, Recorded, check_played, decode_event};
use shell_support::{ComposerSpec, Scene};
use ubume_core::session::types::UiState;
use ubume_testkit::{Report, load_golden};

fn decode_scene(step: &Value, events: &[Value], run_runtime: &Value) -> Scene {
    let props = &step["props"];
    let list = |name: &str| {
        props[name]
            .as_array()
            .map(|indexes| {
                indexes
                    .iter()
                    .map(|i| decode_event(&events[i.as_u64().unwrap_or(0) as usize], run_runtime))
                    .collect()
            })
            .unwrap_or_default()
    };
    let ui: UiState = serde_json::from_value(props["ui"].clone()).expect("ui state");
    Scene {
        cols: props["cols"].as_u64().unwrap_or(80) as usize,
        rows: props["rows"].as_u64().unwrap_or(24) as usize,
        screen: props["screen"].as_str().unwrap_or("main").to_string(),
        auth_state: serde_json::from_value(props["authState"].clone()).expect("auth state"),
        workspace_label: props["workspaceLabel"].as_str().unwrap_or("").to_string(),
        clear_count: props["clearCount"].as_u64().unwrap_or(0),
        static_events: list("staticEvents"),
        active_events: list("activeEvents"),
        ui,
        panel: props["panel"]
            .as_array()
            .map(|l| {
                l.iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default(),
        composer: ComposerSpec::from_json(&props["composer"]),
        header_config: serde_json::from_value(props["headerConfig"].clone()).expect("header"),
    }
}

#[test]
fn whole_screens_match_the_reference() {
    let golden: Value = load_golden("ui", "transcript_app_shell_scenes.json");
    let run_runtime = &golden["runRuntime"];
    let events = golden["events"].as_array().expect("events").clone();
    let mut report = Report::default();
    let (mut main_frames, mut overlay_frames) = (0, 0);
    for case in golden["cases"].as_array().expect("cases") {
        let name = case["name"].as_str().unwrap_or("").to_string();
        let mut player = Player::new();
        let mut mounted = false;
        let mut carried = false;
        for (number, recorded) in case["steps"].as_array().expect("steps").iter().enumerate() {
            let scene = decode_scene(recorded, &events, run_runtime);
            let note = recorded["note"].as_str().unwrap_or("").to_string();
            let wanted = recorded["frames"].as_array().expect("frames");
            let what = || format!("{name} step {number} ({note})");
            if scene.screen == "main" {
                mounted = true;
                let played = player.play(&scene.owned(true));
                report.check(
                    || format!("{}: frame count", what()),
                    played.len(),
                    wanted.len(),
                );
                for (index, (got, want)) in played.iter().zip(wanted).enumerate() {
                    main_frames += 1;
                    check_played(
                        &mut report,
                        || format!("{} frame {index}", what()),
                        got,
                        &Recorded::decode(want),
                        scene.cols,
                        (number > 0).then_some(carried && index == 0),
                    );
                }
                carried = false;
                continue;
            }
            let mut written = 0;
            if mounted {
                for played in player.play(&scene.owned(false)) {
                    written += played.written.len();
                    carried |= played.frame.history_reset;
                }
            }
            let statics = wanted
                .iter()
                .filter(|f| !f["static"].as_str().unwrap_or("").is_empty())
                .count();
            report.check(
                || format!("{}: nothing written behind the overlay", what()),
                (written, statics),
                (0, 0),
            );
            overlay_frames += 1;
            check_frame(
                &mut report,
                || format!("{}: overlay rows", what()),
                &scene.overlay_element(),
                scene.cols,
                wanted.last().expect("a frame")["live"]
                    .as_str()
                    .unwrap_or(""),
            );
        }
    }
    assert!(main_frames >= 30, "only {main_frames} main frames");
    assert!(overlay_frames >= 8, "only {overlay_frames} overlay frames");
    report.finish("whole screens");
}
