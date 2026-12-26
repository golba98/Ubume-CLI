//! Replays `golden/cli/overlays_sessions_screens_{a,b}.json`: each saved-session overlay as the
//! reference's `App` draws it after the same keys, against the screen this application draws,
//! cell by cell with colors, at three terminal sizes.
#![cfg(unix)]

mod app_overlays;
mod app_support;
mod overlays_sessions;

use app_overlays::{Frame, Step, reference_screen, run_script};
use overlays_sessions::{opening, seed_all, send, sessions_host};
use serde::Deserialize;
use ubume_testkit::{IsolatedEnv, load_golden};

#[derive(Deserialize)]
struct Scene {
    #[serde(flatten)]
    frame: Frame,
    keys: Vec<String>,
}

#[derive(Deserialize)]
struct Golden {
    frames: Vec<Scene>,
}

fn replay(file: &str) {
    let golden: Golden = load_golden("cli", file);
    assert!(!golden.frames.is_empty());
    let mut compared = 0;
    for scene in &golden.frames {
        let frame = &scene.frame;
        let sandbox = IsolatedEnv::new();
        let host = sessions_host(&sandbox);
        app_support::write(
            &format!("{}/.ubume-settings.json", host.home),
            r##"{"ui":{"theme":"custom","customTheme":{"accent":"#112233"}}}"##,
        );
        seed_all(&host);
        let mut script = opening();
        for key in &scene.keys {
            script.push(send(key));
            // Each key's effects (a catalog read, a transcript read) finish before the next.
            script.extend((0..3).map(|_| app_overlays::call(|_, _| {})));
        }
        script.push(Step::Snap);
        let ran = run_script(&host, frame.columns, frame.rows, script);
        let want = reference_screen(frame);
        let got = ran.pictures[0].clone();
        got.assert_looks_like(
            &want,
            &format!("{} at {}x{}", frame.name, frame.columns, frame.rows),
        );
        compared += 1;
    }
    assert_eq!(compared, golden.frames.len());
}

#[test]
fn the_session_overlays_look_like_the_references_a() {
    replay("overlays_sessions_screens_a.json");
}

#[test]
fn the_session_overlays_look_like_the_references_b() {
    replay("overlays_sessions_screens_b.json");
}
