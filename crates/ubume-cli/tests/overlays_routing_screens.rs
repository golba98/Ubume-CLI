//! Replays `golden/cli/overlays_routing_screens.json`: the provider picker, the provider
//! setup prompt, the model picker, the reasoning picker and the auth panel as the reference's
//! `App` draws them, against the screen this application draws, cell by cell with colors, at
//! three terminal sizes. The golden carries the files each scenario saves.

mod app_overlays;
mod app_support;
mod overlays_routing;

use app_overlays::{reference_screen, run_script};
use overlays_routing::{Frame, machine, script};
use serde::Deserialize;
use ubume_testkit::load_golden;

#[derive(Deserialize)]
struct Golden {
    frames: Vec<Frame>,
}

#[test]
fn the_routing_screens_look_like_the_references() {
    let golden: Golden = load_golden("cli", "overlays_routing_screens.json");
    assert!(!golden.frames.is_empty());
    let mut compared = 0;
    for frame in &golden.frames {
        let (_sandbox, host, _server) = machine(&frame.setup);
        let ran = run_script(&host, frame.columns, frame.rows, script(frame));
        let want = reference_screen(&frame.picture());
        ran.pictures[0].assert_looks_like(
            &want,
            &format!("{} at {}x{}", frame.name, frame.columns, frame.rows),
        );
        compared += 1;
    }
    assert_eq!(compared, golden.frames.len());
}
