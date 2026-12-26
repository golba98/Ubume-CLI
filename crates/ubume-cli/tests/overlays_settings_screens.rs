//! Replays `golden/cli/overlays_settings_screens.json`: each settings screen as the reference's
//! `App` draws it, against the screen this application draws, cell by cell with colors, at
//! three terminal sizes.

mod app_overlays;
mod app_support;
mod overlays_settings;

use app_overlays::{Step, reference_screen, run_script};
use overlays_settings::{Scenario, machine, opening, typed};
use serde::Deserialize;
use ubume_testkit::{IsolatedEnv, load_golden};

#[derive(Deserialize)]
struct Golden {
    frames: Vec<Scenario>,
}

#[test]
fn the_settings_screens_look_like_the_references() {
    let golden: Golden = load_golden("cli", "overlays_settings_screens.json");
    assert!(!golden.frames.is_empty());
    let mut compared = 0;
    for frame in &golden.frames {
        let sandbox = IsolatedEnv::new();
        let env: Vec<(&str, &str)> = frame
            .env
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str()))
            .collect();
        let host = machine(&sandbox, frame.providers.as_ref(), &env);
        let mut script = opening(&frame.open);
        script.extend(frame.keys.iter().map(|text| typed(text)));
        script.push(Step::Snap);
        let ran = run_script(&host, frame.columns, frame.rows, script);
        let want = reference_screen(&app_overlays::Frame {
            name: frame.name.clone(),
            columns: frame.columns,
            rows: frame.rows,
            ansi: frame.ansi.clone(),
        });
        ran.pictures[0].assert_looks_like(
            &want,
            &format!("{} at {}x{}", frame.name, frame.columns, frame.rows),
        );
        compared += 1;
    }
    assert_eq!(compared, golden.frames.len());
}
