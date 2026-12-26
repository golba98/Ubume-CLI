//! Replays `golden/cli/overlays_settings_animation.json`: the logo rendering preview over time.
//! The reference wrote its frames in real time; this application runs on a clock that jumps from
//! timer to timer. Every distinct screen the reference showed must appear, in order, among the
//! screens drawn here, and both must end on the same one.

mod app_overlays;
mod app_support;
mod overlays_settings;

use app_overlays::{Frame, reference_screen};
use overlays_settings::{At, machine, opening, run_timed, typed};
use serde::Deserialize;
use ubume_testkit::{Grid, IsolatedEnv, load_golden};

#[derive(Deserialize)]
struct Delta {
    text: String,
}

#[derive(Deserialize)]
struct Run {
    name: String,
    columns: u16,
    rows: u16,
    keys: Vec<String>,
    replay: Vec<String>,
    base: String,
    deltas: Vec<Delta>,
}

#[derive(Deserialize)]
struct Golden {
    runs: Vec<Run>,
}

fn same(a: &Grid, b: &Grid) -> bool {
    a.differences(b, 1).is_empty()
}

/// The screens in order, a screen that equals the one before it left out.
fn distinct(grids: Vec<Grid>) -> Vec<Grid> {
    let mut out: Vec<Grid> = Vec::new();
    for grid in grids {
        if out.last().is_none_or(|last| !same(last, &grid)) {
            out.push(grid);
        }
    }
    out
}

#[test]
fn the_preview_moves_as_the_reference_does() {
    let golden: Golden = load_golden("cli", "overlays_settings_animation.json");
    assert!(!golden.runs.is_empty());
    let mut compared = 0;
    for run in &golden.runs {
        let what = &run.name;
        let wanted_screen = |ansi: String| {
            reference_screen(&Frame {
                name: run.name.clone(),
                columns: run.columns,
                rows: run.rows,
                ansi,
            })
        };
        let mut text = run.base.clone();
        let mut wanted = vec![wanted_screen(text.clone())];
        for delta in &run.deltas {
            text.push_str(&delta.text);
            wanted.push(wanted_screen(text.clone()));
        }
        let wanted = distinct(wanted);

        let sandbox = IsolatedEnv::new();
        let host = machine(&sandbox, None, &[]);
        let mut script: Vec<(u64, At)> = Vec::new();
        let mut at = 0;
        for step in opening("/preferences") {
            script.push((at, At::Do(step_action(step))));
            at += 10;
        }
        for key in &run.keys {
            script.push((at, At::Do(step_action(typed(key)))));
            at += 10;
        }
        at += 500;
        script.push((at, At::Snap));
        at += 20;
        // A picture every 10 ms from the first replay key on, so no frame between is missed.
        let mut snap_at = at;
        for (index, key) in run.replay.iter().enumerate() {
            script.push((at + 40 * index as u64, At::Do(step_action(typed(key)))));
        }
        for _ in 0..90 {
            script.push((snap_at, At::Snap));
            snap_at += 10;
        }
        let ran = run_timed(&host, run.columns, run.rows, None, None, script);
        if !what.contains("animation-off") {
            assert!(
                wanted.len() >= 8,
                "{what}: the reference moved through few screens"
            );
        }
        let got = distinct(ran.pictures.clone());
        // Every screen the reference showed after the replay appears here, in the same order.
        let mut next = 0;
        for (index, screen) in wanted.iter().enumerate() {
            let found = got[next..].iter().position(|grid| same(grid, screen));
            let Some(found) = found else {
                panic!(
                    "{what}: reference screen {index} of {} is not among the {} screens drawn \
                     here after #{next}\n--- want\n{}\n--- last drawn\n{}",
                    wanted.len(),
                    got.len(),
                    screen.text().join("\n"),
                    got.last()
                        .map(|grid| grid.text().join("\n"))
                        .unwrap_or_default(),
                );
            };
            next += found + 1;
        }
        let (last, final_want) = (got.last().expect("a picture"), wanted.last().expect("one"));
        last.assert_looks_like(final_want, &format!("{what}: the last screen"));
        compared += wanted.len();
    }
    assert!(compared >= golden.runs.len());
}

/// A step of a script as a handler.
fn step_action(
    step: app_overlays::Step,
) -> ubume_cli::runtime::event_loop::Task<ubume_cli::app::App> {
    match step {
        app_overlays::Step::Do(action) => action,
        app_overlays::Step::Snap => Box::new(|_, _| {}),
    }
}
