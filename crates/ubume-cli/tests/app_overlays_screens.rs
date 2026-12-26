//! Replays `golden/cli/app_overlays_screens.json`: each overlay screen as the reference's
//! `App` draws it, against the screen this application draws, cell by cell with colors, at
//! three terminal sizes.

mod app_overlays;
mod app_support;

use app_overlays::{Frame, Step, call, down, enter, reference_screen, run_script, screen_host};
use serde::Deserialize;
use ubume_cli::app::overlays::use_overlay_routing::{open_permissions_panel, open_theme_picker};
use ubume_core::session::types::Screen;
use ubume_testkit::{IsolatedEnv, load_golden};

#[derive(Deserialize)]
struct Golden {
    frames: Vec<Frame>,
}

fn opening(name: &str) -> Vec<Step> {
    let keys = |count: usize| -> Vec<Step> { (0..count).map(|_| down()).collect() };
    // Let what starts with the application (the model discovery) finish first.
    let mut script: Vec<Step> = (0..10).map(|_| call(|_, _| {})).collect();
    match name {
        "theme-picker" => script.push(call(open_theme_picker)),
        "startup-logo-picker" => script.push(call(|app, _| {
            app.state.screen.set(Screen::StartupLogoPicker)
        })),
        "startup-animation-picker" => script.push(call(|app, _| {
            app.state.screen.set(Screen::StartupAnimationPicker)
        })),
        "startup-header-picker" => script.push(call(|app, _| {
            app.state.screen.set(Screen::StartupHeaderPicker)
        })),
        _ => script.push(call(open_permissions_panel)),
    }
    match name {
        "permissions-approval-picker" => script.push(enter()),
        "permissions-sandbox-picker" => {
            script.extend(keys(1));
            script.push(enter());
        }
        "permissions-network-picker" => {
            script.extend(keys(2));
            script.push(enter());
        }
        "permissions-add-writable-root" => {
            script.extend(keys(4));
            script.push(enter());
        }
        _ => {}
    }
    script.push(Step::Snap);
    script
}

#[test]
fn the_overlay_screens_look_like_the_references() {
    let golden: Golden = load_golden("cli", "app_overlays_screens.json");
    assert!(!golden.frames.is_empty());
    let mut compared = 0;
    for frame in &golden.frames {
        let sandbox = IsolatedEnv::new();
        let host = screen_host(&sandbox);
        app_support::write(
            &format!("{}/.ubume-settings.json", host.home),
            r##"{"ui":{"theme":"custom","customTheme":{"accent":"#112233"}}}"##,
        );
        let ran = run_script(&host, frame.columns, frame.rows, opening(&frame.name));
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
