//! Replays `golden/cli/overlays_routing_screens.json`: the provider picker, the provider
//! setup prompt and the auth panel as the reference's `App` draws them, against the screen
//! this application draws, cell by cell with colors, at three terminal sizes. The golden
//! carries the files each scenario saves.
//!
//! The model picker and the reasoning picker are Ubume's own: their screens of the same
//! scenes are in `snapshots/cli/routing_pickers`.

mod app_overlays;
mod app_support;
mod overlays_routing;

use app_overlays::{reference_screen, run_script};
use overlays_routing::{DOWN, Frame, RIGHT, Setup, machine, script};
use serde::Deserialize;
use ubume_testkit::{Snapshots, load_golden};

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

/// The saved files of a scene, its command and the keys after it.
type Scene = (&'static str, Setup, &'static str, &'static [&'static str]);

fn picker_scenes() -> Vec<Scene> {
    // Claude as the versions before saved it: no level.
    let mut claude = Setup::claude();
    claude.providers["activeRoute"] = ubume_json::json!({
        "providerId": "anthropic", "modelId": "opus", "backendKind": "claude-code-auth"
    });
    let mut without_models = Setup::codex();
    without_models.codex_models = None;
    let local = Setup::local(&["alpha", "beta", "gamma"]);
    vec![
        ("model_claude", claude.clone(), "/models", &[]),
        ("model_claude_moved", claude, "/models", &[DOWN, RIGHT]),
        ("model_codex", Setup::codex(), "/models", &[]),
        (
            "model_codex_moved",
            Setup::codex(),
            "/models",
            &[DOWN, RIGHT, RIGHT],
        ),
        ("model_codex_empty", without_models, "/models", &[]),
        ("model_local", local, "/models", &[]),
        ("model_local_down", Setup::local_down(), "/models", &[]),
        ("reasoning", Setup::codex(), "/reasoning", &[]),
        ("reasoning_moved", Setup::codex(), "/reasoning", &[DOWN]),
    ]
}

#[test]
fn the_pickers_of_the_running_application_look_as_recorded() {
    let mut snapshots = Snapshots::new("cli/routing_pickers");
    for (name, setup, open, keys) in picker_scenes() {
        for (columns, rows) in [(100, 30), (60, 20)] {
            let frame = Frame {
                name: name.to_string(),
                columns,
                rows,
                setup: setup.clone(),
                open: open.to_string(),
                keys: keys.iter().map(|key| key.to_string()).collect(),
                action: None,
                ansi: String::new(),
            };
            let (_sandbox, host, _server) = machine(&frame.setup);
            let ran = run_script(&host, columns, rows, script(&frame));
            snapshots.screen(&format!("{name}_{columns}x{rows}"), &ran.pictures[0]);
        }
    }
    snapshots.finish();
}
