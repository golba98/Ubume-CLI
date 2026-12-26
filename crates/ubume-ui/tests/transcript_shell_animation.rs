//! Replays `golden/ui/transcript_shell_animation.json`: the compact header's entrance
//! animation at chosen moments (the reference holds its timers and clock, the test moves the
//! manual clock to the same offsets), including a prompt arriving mid-animation.

mod transcript_support;

use serde_json::Value;
use transcript_support::{Owned, Player, Recorded, check_played};
use ubume_testkit::{Report, load_golden};

/// The instant the reference's frozen clock starts at (and the manual clock too).
const START: f64 = 1_000_000.0;

#[test]
fn animation_matches_the_reference() {
    let golden: Value = load_golden("ui", "transcript_shell_animation.json");
    let run_runtime = &golden["runRuntime"];
    let events: Vec<Value> = golden["events"].as_array().expect("events").clone();
    let mut report = Report::default();
    let mut checks = 0;
    for case in golden["cases"].as_array().expect("cases") {
        let name = case["name"].as_str().unwrap_or("").to_string();
        let mut player = Player::new();
        for (number, step) in case["steps"].as_array().expect("steps").iter().enumerate() {
            let owned = Owned::decode(&step["props"], &events, run_runtime);
            let played = match step["at"].as_f64() {
                Some(at) if number > 0 => player.tick(&owned, START + at),
                _ => player.show(&owned),
            };
            let note = step["note"].as_str().unwrap_or("").to_string();
            let wanted = step["frames"].as_array().expect("frames");
            let what = || format!("{name} step {number} ({note})");
            report.check(
                || format!("{}: frame count", what()),
                played.len(),
                wanted.len(),
            );
            for (index, (got, want)) in played.iter().zip(wanted).enumerate() {
                checks += 1;
                check_played(
                    &mut report,
                    || format!("{} frame {index}", what()),
                    got,
                    &Recorded::decode(want),
                    owned.cols,
                    None,
                );
            }
        }
    }
    report.finish("transcript shell animation");
    assert!(checks >= 10, "only {checks} frames compared");
}
